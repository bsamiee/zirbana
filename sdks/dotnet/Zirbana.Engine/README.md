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

[`Zirbana`](https://github.com/bsamiee/zirbana/blob/main/sdks/dotnet/Zirbana/README.md) comes with this package. It reads connections and sends jobs. The definition is in [C#](https://github.com/bsamiee/zirbana/blob/main/sdks/dotnet/Zirbana.Definition/README.md), [TypeScript](https://github.com/bsamiee/zirbana/blob/main/sdks/typescript/zirbana/README.md), [Python](https://github.com/bsamiee/zirbana/blob/main/sdks/python/zirbana/README.md) or [Rust](https://github.com/bsamiee/zirbana/blob/main/crates/definition/declarations/README.md). The installation bundle has the `zirbana` command for all of them.

To develop the SDK itself, [reference a checkout](#041-checkout).

## [01]-[JOBS]

`WorkAsync` runs a handler for each job of a queue the app receives. This worker prints the order and job IDs for the `mail` app's `receipts` queue.

```csharp
using System.Text.Json;
using Zirbana;
using Zirbana.MailApp;

Engine engine = new();
await engine.WorkAsync(
    Resources.Receipts.Read(),
    async (job, cancelled) =>
    {
        Order order = job.Payload.Deserialize<Order>()!;
        await Console.Out.WriteLineAsync($"Order {order.Id}, job {job.Id}".AsMemory(), cancelled);
    },
    new() { Slots = 10, Timeout = TimeSpan.FromMinutes(2) });

internal sealed record Order(string Id);
```

Workers drain at the first SIGTERM or SIGINT, and the next one ends the program. Under a generic host, pass the token of a `BackgroundService` as `stopping`, which drains it in place of the signals. The [orders example](https://github.com/bsamiee/zirbana/blob/main/examples/orders/Shop/Orders.cs) has such a service.

Jobs run at least once, and attempts of one job can overlap. For a single delivery, pass `job.Id` to a supplier that deduplicates requests for the full retry period.

- Throw to repeat a job after a wait. Return `Outcome.Retry(delay)` to choose the wait, and `Outcome.Failed(reason)` to give up
- After 5 failed attempts, which can take only 15 seconds, a job is a dead letter. Set `Retry` to survive longer outages
- Dead letters stay until an operator releases them or monitoring releases them after alert delivery
- Released letters expire after the queue's `keep` from failure, seven days by default. Unresolved effects keep the letter from expiring
- Pass the `TIME/UUID` of a letter from `queue dead` as `--letter` to replay, release or discard it
- `queue replay` resets attempts and keeps the job ID and steps. Cancellation or another job's reservation of the key blocks replay
- Resolve pending effects with the supplier before `queue discard` deletes their keys and receipts
- Seeking a stream back replaces delivery history and can repeat effects
- State a `Timeout`. Without one, a handler that hangs keeps its job and slot forever
- `Slots` counts handlers. Requests that one handler makes at once share its slot, so limit them yourself
- `job.Enqueued` is the time the job arrived, also on a later attempt
- `job.Deadline` is the end of a job that was sent with a `Deadline`
- Jobs past their `Deadline` are dead letters with the cause `expired`, whatever attempts are left
- Pass `cancelled` on. Handlers that ignore it run on beside the next attempt
- `job.Cancellation` says why `cancelled` was signaled: `Timeout` of this attempt, `Expired` for the job's deadline, `Shutdown`, `Lost` or `Suspended`
- `Lost` means that another worker took the job
- In a drain, handlers have `GracePeriod` to finish, 8 seconds by default. Unfinished jobs can run again
- Drains signal `cancelled` only once that time is over
- For a longer wait [pause the job](#012-pauses), which lets the worker go
- What a handler records and returns within `GracePeriod` after its `Timeout` or `Deadline` still counts
- `WorkAsync` and `SubscribeAsync` wait for handlers that ignore cancellation, even after the grace period
- Allow `GracePeriod` plus one lease in `HostOptions.ShutdownTimeout` for settlement. The default grace and lease can need 38 seconds
- `WorkAsync` throws an `EngineException` after handler cleanup if the engine ends by itself. Restart depends on the host and container settings
- `ExitStatus` of that exception says [what helps](https://github.com/bsamiee/zirbana/blob/main/cli/README.md#03-results), such as 75 for another try
- Set `Failed` to call your logger for a failed attempt. The worker ends if `Failed` throws
- Add the `ActivitySource` named `Zirbana` to OpenTelemetry for one span per attempt
- In a named environment, workers are known by their process, release and copy, from variables such as `ZIRBANA_RELEASE`
- With a schema in `message`, `Job<ReceiptsMessage>.Payload` has the generated type. Payloads that do not match it fail before your handler runs
- Without a schema, `Payload` is a `JsonElement`
- `Json` states how payloads, signals and results of steps are read. Trimmed apps set the options of their `JsonSerializerContext`
- Payloads nested deeper than 127 levels need `Json = new() { MaxDepth = … }`, unless the handler takes a `JsonElement`
- `Schedules` sends jobs at the times of a cron expression, as in `Schedules = [new() { Cron = "0 4 * * * [Europe/Vienna]", Name = "digest" }]`

### [01.1]-[STEPS]

Steps record work, so that a retry goes on where the last attempt ended. Here `QuoteAsync`, `AuditAsync` and `MailAsync` belong to the app.

```csharp
await engine.WorkAsync(Resources.Receipts.Read(), async (job, cancelled) =>
{
    Task<Quote> quoted = job.StepAsync("quote", () => QuoteAsync(job.Payload, cancelled));
    await Task.WhenAll(quoted, job.StepAsync("audit", () => AuditAsync(job.Payload, cancelled)));
    Quote quote = await quoted;
    await job.StepAsync("mail", () => MailAsync(quote, job.IdempotencyKey("mail"), cancelled));
});
```

`job.IdempotencyKey(name)` gives the same key anywhere in this job, including inside nested steps and across retries. Give each distinct request a distinct name.

- Retries restart the handler and read recorded results. Ordinary steps can repeat if the worker dies before recording them
- Ordinary steps can run side by side and call other steps
- Decoding errors fail the step even when the handler catches the exception
- Calls of the same kind and name count within their enclosing step. Replaying a recorded parent skips its children
- Unfinished parents must read their recorded children again before finishing
- Handlers that branch on the time or another reading can take another branch on a retry. Record the reading in a step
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
});
```

`StepExternalAsync` reserves a key for this occurrence of the step under its parent before calling `ChargeOrderAsync`. Pass that key to the supplier. After an interruption, `FindChargeAsync` receives the same key and any saved receipt. It must also work when the worker lost the reply before saving a receipt.

- You can nest `StepExternalAsync` inside `StepAsync` or `StepInTransactionAsync`. Rolling back leaves the supplier request in place
- Successful lookups skip dispatch. The engine refuses a step inside a supplier callback and fails the attempt
- Return `new EffectOutcome<Charge>.Applied(result, receipt)` for an applied charge. The receipt is optional
- Return `new EffectOutcome<Charge>.Unknown(receipt)` to retry lookup with any saved receipt. `EffectUnknownException` reports the key and receipt
- Return `new EffectOutcome<Charge>.Absent()` only when lookup confirms no request exists and repeating the request is safe
- Draining lets a lookup record a confirmed charge. The worker leaves a fresh dispatch for the next attempt
- If cancellation interrupts recording, `EffectUnknownException` carries the key and the most recent receipt
- Timeouts and expired supplier records leave the outcome unknown
- New jobs get new effect keys. Keep one charge per order in application data if resubmissions can outlive the queue key
- After a lost commit reply, the SDK reads back the step or completion
- Let the worker retry after `CommitUnknownException`, which identifies the job and delivery if the lookup fails

### [01.2]-[PAUSES]

Handlers that sleep or wait for a signal are async iterators. They yield the pause, and the worker lets the job go. When the pause is over, the handler starts again, reads its recorded steps and goes on behind the `yield`.

```csharp
await engine.WorkAsync(Resources.Receipts.Read(), ApproveAsync);

static async IAsyncEnumerable<JobCommand> ApproveAsync(Job<ReceiptsMessage> job, [EnumeratorCancellation] CancellationToken cancelled)
{
    Quote quote = await job.StepAsync("quote", () => QuoteAsync(job.Payload, cancelled));
    SignalWait<Approval> approval = JobCommand.Wait<Approval>($"approved {quote.Id}", TimeSpan.FromDays(2));
    yield return approval;
    if (approval.Result is not SignalResult<Approval>.Signal { Payload: var given })
    {
        yield return Outcome.Failed("Nobody approved the quote");
        yield break;
    }

    yield return JobCommand.Sleep(TimeSpan.FromHours(1));
    await job.StepAsync("mail", () => MailAsync(quote, given, job.IdempotencyKey("mail"), cancelled));
}
```

- Nothing behind the `yield` of a suspended job runs. `finally` and `using` let go of what the handler holds, and no `catch` sees the suspension
- C# has no `yield` in a lambda, so the effect of a step can neither sleep nor wait
- Steps that fail beside the `yield` fail the pause. `Failed` then gets an `EngineException` with the step's exception as its `InnerException`
- `Wait` ends with a `Signal` and its payload, or with `Timeout`. Read `Result` after the `yield`
- Yielding an `Outcome` ends the job with it. A handler that runs to its end completes the job
- Pauses begin once the worker has decoded the results of all steps before them
- Other handlers can stay lambdas. Take a method or a local function for one that pauses

### [01.3]-[STREAMS]

`SubscribeAsync` runs a handler for each record of a stream. Consumers with one name share the records, and each name gets all of them. A new name begins at `From`, and a known one where it stopped.

```csharp
await engine.SubscribeAsync(
    Resources.Events.Read(),
    "thumbnails",
    (record, cancelled) => RenderAsync(record.Payload, record.Position, cancelled),
    new() { From = InitialPosition.End });
```

To push records to browsers as they come, [follow the stream](https://github.com/bsamiee/zirbana/blob/main/sdks/dotnet/Zirbana/README.md#03-follow_a_stream) without a consumer.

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

- `Resources.Receipts.Queue` sends and receives, whichever side the app has
- Lease and read `Queue` in place of `Resources.Receipts` to send to a handler or work off what the app sent
- `DisposeAsync` writes a release that failed to standard error, so the failure of the test stays the one you see. `ReleaseAsync` throws it
- Constants of another app throw a `KeyNotFoundException`, also when both apps have a `db`
- `FixtureException` names what the engine refused, and its `Field` is the path of an invalid field
- `Class` says what helps, such as `FailureClass.Unavailable` for a Docker that is gone
- `EngineException` with an `ExitStatus` says that the engine of the fixture ended, and what it leased goes back
- For malformed connection values, inspect `ResourceException.Faults`
- Tests find the project once `zirbana generate` ran there. Tests outside of it set `Directory` of the `Engine`
- `Environment` of the `Engine` sets variables for a leased app, which otherwise has those your test has when it begins
- [Development](https://github.com/bsamiee/zirbana/blob/main/docs/design/development.md#05-fixtures) states what fixtures contain and cannot test

## [03]-[COMMANDS]

`Engine.InvokeAsync` takes typed operation arguments and returns a result or a failure with any partial result. Project commands search upward from `Directory` for the nearest definition. To use a [compiled definition](https://github.com/bsamiee/zirbana/blob/main/docs/design/definition.md#011-compiled_definitions) in its place, pass `definition:` with the result of `Requests.Config`. This example starts a deployment and follows its run.

```csharp
using Zirbana;
using Zirbana.Operations;

Engine engine = new() { Directory = "/srv/studio" };
var started = await engine.InvokeAsync(Requests.Apply, new() { Environment = "production", Submission = Submission.Detach });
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
- Follow `Failure.Next` with `await engine.InvokeAsync(next)`, which returns the result as a `JsonElement`
- `SuggestedCallUnrecognized` has lost its name and throws `NotSupportedException`, so run that one from the text of the failure
- Match a word of a report by its case, as in `DeadLetterCause.Cancelled`. `Word` holds the text of each, also of `Unrecognized`
- Newer engines can send a case this version does not know: `JsonElement`, or `Unrecognized` with its `Fields` where cases have a tag
- Cancelling a follow leaves the worker running. Use `Requests.RunCancel` to request a stop
- If the worker failed to start, review the environment's release history before retrying with `Requests.RunResume`

`Requests.RunCancel` and `Requests.RunResume` return the observed status. Use `Requests.RunFollow` to wait for the outcome. A completed call can report a failed deployment. Match `Result.Status` against `RunStateFailed` to read `Failure.Partial`.

`RunStateSucceeded`, `RunStateFailed` and `RunStateCancelled` are final even when `End` is `null`. A follow returns once it reported every event behind `After`. Zero in `End` means no events. If the final sequence is unknown, save the last processed sequence and follow again once the event history is readable.

Passing an already cancelled token throws `OperationCanceledException` before launch. After launch, cancellation preserves a complete reply. For an unreadable reply, catch `EngineException` directly or find it in `OperationCanceledException.InnerException` after cancellation.

Read `ExitStatus` and `Diagnostics` from the `EngineException`. When `error.Follow is { } follow`, reconnect with `await engine.InvokeAsync(Requests.RunFollow, follow)`. Follow, resume and cancel preserve the original run and cursor before the first event. For `Requests.Apply`, pass `IProgress<Progress>` so the SDK can learn the run ID before the receipt arrives. Repeating the deployment can start another run.

Live progress can extend beyond the report page. Events of a kind this version does not know arrive as `ProgressUnrecognized`. Behind a gap in the run sequence, later events still arrive, and `Follow.After` stays before the gap. The SDK advances `Follow.After` when `Report` returns for a `ProgressRunEvent`. With `Progress<T>`, callbacks can still be pending. Set `After` to the last sequence you processed without a gap, even when `Follow.After` is higher.

- For `Exec`, `Connect` and `Logs`, inspect `Result.ExitCode`, `Result.Signal` and `Result.Interruption` even on a completed call
- While `Requests.Up` follows local edits, read `ProgressCurrent.Current` for each process with its ports
- `Requests.Up` and `Requests.TelemetryServe` go on until `cancellationToken` ends them, so take addresses from `progress`
- `ProgressSettled` says that all processes run from your latest edit, or failed on it
- `RunAsync` returns [command](https://github.com/bsamiee/zirbana/blob/main/cli/README.md) output and exit status
- `Command` returns a `ProcessStartInfo` for `Process.Start`, for `logs --follow` and commands that need a terminal

### [03.1]-[DEAD_LETTERS]

Use `Requests.QueueDead` with the queue address and order key. This example selects a single failure in a single database. The app's `ShouldReplay` reviews the cause and any pending supplier calls.

```csharp
QueueDeadInput query = new() { Address = "queue:receipts", Environment = "production", Key = orderId };
var found = await engine.InvokeAsync(Requests.QueueDead, query);
if (found is OperationResultCompleted<QueueReport<IReadOnlyDictionary<string, DeadLetter>>>
    { Result.Databases: [{ Database: var database, Result: { Count: 1 } letters }] } && letters.Single() is (var address, var letter) && ShouldReplay(letter))
{
    var replay = await engine.InvokeAsync(Requests.QueueReplay, new()
    {
        Address = query.Address,
        Environment = query.Environment,
        Database = database,
        Letter = address,
    });
    Console.WriteLine(replay);
}
```

`Requests.QueueDiscard` and `Requests.QueueRelease` use the same fields. If a replayed job fails again, that letter has another address.

## [04]-[ENGINE]

Commands, workers and fixtures run in the engine, a native program. The package contains it. `Executable` of an `Engine` names another one.

- Deploy the output of `dotnet publish`. `dotnet build` copies the engine of the build computer alone, which does not run on another platform
- In a Dockerfile of your own with another `USER`, copy the app with `COPY --chmod=a+rX`. NuGet lets only the owner run the engine

See [definition versions](https://github.com/bsamiee/zirbana/blob/main/docs/design/definition.md) for SDK releases the engine reads. Keep packages that handle jobs on the worker protocol of their engine.

### [04.1]-[CHECKOUT]

Add a `ProjectReference` to `sdks/dotnet/Zirbana.Engine/Zirbana.Engine.csproj`. It contains no engine, so [build one](https://github.com/bsamiee/zirbana/blob/main/README.md#03-run) and state its path, as in `new Engine { Executable = "/path/to/zirbana/target/debug/zirbana" }`.

Images omit projects outside your folder and the engine built there. Run a worker on your computer with `zirbana exec app:mail -- dotnet run`.
