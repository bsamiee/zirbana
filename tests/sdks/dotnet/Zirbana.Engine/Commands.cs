using System.Diagnostics;
using System.Globalization;
using System.Text.Json;
using Zirbana;
using Zirbana.Operations;

// --- [TYPES] ---------------------------------------------------------------------------

internal sealed class Needs : IProgress<Progress>
{
    public void Report(Progress change)
    {
        if (change is ProgressRunEvent { Phase: ProgressPhaseWaiting waiting }) Console.WriteLine(JsonSerializer.Serialize(waiting.Needs.Keys));
    }
}

internal sealed class Unrecognized : IProgress<Progress>
{
    public List<IEnumerable<string>> Fields { get; } = [];

    public void Report(Progress change)
    {
        if (change is ProgressUnrecognized { Fields: var fields }) Fields.Add(fields.Keys);
    }
}

internal sealed class Interrupt(CancellationTokenSource stop) : IProgress<Progress>
{
    public void Report(Progress change)
    {
        if (change is not ProgressRun) return;
        stop.Cancel();
        stop.Token.ThrowIfCancellationRequested();
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

internal static class Commands
{
    public static Task<int> RunAsync(string folder, string operation, string[] arguments)
    {
        Engine engine = new() { Directory = folder, Environment = new Dictionary<string, string> { ["MODE"] = "production" } };
        return operation switch
        {
            "follow" => FollowAsync(engine, ulong.Parse(arguments[0], CultureInfo.InvariantCulture)),
            "interrupt" => InterruptAsync(engine),
            "config" => RepeatAsync(engine),
            "next" => ComplyAsync(engine),
            "newer" => ReadNewerAsync(engine),
            "start" => StartAsync(engine, arguments),
            "cancel" => ExecuteAsync(engine, arguments, TimeSpan.FromSeconds(1)),
            _ => ExecuteAsync(engine, arguments, Timeout.InfiniteTimeSpan),
        };
    }

    private static async Task<int> FollowAsync(Engine engine, ulong after)
    {
        RunFollowInput started = await LoseAsync(Requests.Apply, new());
        RunFollowInput cancelled = await LoseAsync(Requests.RunCancel, new() { Id = started.Id, Environment = started.Environment, After = started.After });
        RunFollowInput followed = await LoseAsync(Requests.RunFollow, cancelled with { After = after });
        if (await engine.InvokeAsync(Requests.RunFollow, followed) is not OperationResultCompleted<RunReport> { Result: var report }) return 1;
        Console.WriteLine(JsonSerializer.Serialize(new[] { report.Cursor }));
        return 0;

        async Task<RunFollowInput> LoseAsync<TInput, TOutput>(Operation<TInput, TOutput> operation, TInput input)
        {
            try
            {
                await engine.InvokeAsync(operation, input, new Needs());
            }
            catch (OperationException error) when (error.Follow is { } follow)
            {
                return follow;
            }

            throw new InvalidOperationException("The engine answered a call it should have lost");
        }
    }

    private static async Task<int> InterruptAsync(Engine engine)
    {
        using CancellationTokenSource stop = new();
        try
        {
            if (await engine.InvokeAsync(Requests.Apply, new() { Submission = Submission.Detach }, new Interrupt(stop), cancellationToken: stop.Token) is not OperationResultCompleted<ApplyReport>
                { Result: ApplyReportReceipt { Value: var run } }) return 1;
            Console.WriteLine(JsonSerializer.Serialize(new { answered = true, id = run.Id, environment = run.Environment }));
        }
        catch (OperationCanceledException error) when (error.InnerException is OperationException { Follow: { } run })
        {
            Console.WriteLine(JsonSerializer.Serialize(new { answered = false, id = run.Id, environment = run.Environment }));
        }

        return 0;
    }

    private static async Task<int> RepeatAsync(Engine engine)
    {
        if (await engine.InvokeAsync(Requests.Config, new()) is not OperationResultCompleted<Backend> { Result: var definition }) return 1;
        if (await engine.InvokeAsync(Requests.Config, new(), definition: definition) is not OperationResultCompleted<Backend> { Result: var repeated }) return 1;
        Console.WriteLine(JsonSerializer.Serialize(new { result = new { backend = repeated.Backend2 } }));
        return 0;
    }

    private static async Task<int> ComplyAsync(Engine engine)
    {
        if (await engine.InvokeAsync(Requests.Config, new()) is not OperationResultFailed<Backend> { Failure.Next: { } next }) return 1;
        try
        {
            if (await engine.InvokeAsync(next) is not OperationResultCompleted<JsonElement> { Result: var result }) return 1;
            Console.WriteLine(JsonSerializer.Serialize(new { status = "completed", result }));
        }
        catch (NotSupportedException) when (next is SuggestedCallUnrecognized)
        {
            Console.WriteLine(JsonSerializer.Serialize(new { status = "unknown" }));
        }

        return 0;
    }

    private static async Task<int> ReadNewerAsync(Engine engine)
    {
        Unrecognized progress = new();
        if (await engine.InvokeAsync(Requests.QueueDead, new() { Address = "queue:receipts" }, progress) is not OperationResultCompleted<QueueReport<IReadOnlyDictionary<string, DeadLetter>>>
            { Result.Databases: [{ Result: { Count: 1 } letters }] }) return 1;
        if (await engine.InvokeAsync(Requests.Exec, new() { Program = "app:shop", Command = ["true"] }) is not OperationResultCompleted<Execution> { Result.Stdout.Value: JsonElement captured }) return 1;
        DeadLetter letter = letters.Values.Single();
        string? cause = letter.Cause is DeadLetterCause.Unrecognized { Word: var word } ? word : null;
        Console.WriteLine(JsonSerializer.Serialize(new { progress = progress.Fields, cause, payload = letter.Payload.GetRawText(), captured }));
        return 0;
    }

    private static async Task<int> StartAsync(Engine engine, string[] arguments)
    {
        using System.Diagnostics.Process process = System.Diagnostics.Process.Start(engine.Command(arguments))!;
        await process.WaitForExitAsync();
        return process.ExitCode;
    }

    private static async Task<int> ExecuteAsync(Engine engine, string[] arguments, TimeSpan limit)
    {
        using CancellationTokenSource deadline = new(limit);
        try
        {
            ProcessTextOutput output = await engine.RunAsync(arguments, deadline.Token);
            Console.Out.Write(output.StandardOutput);
            Console.Error.Write(output.StandardError);
            return output.ExitStatus.ExitCode;
        }
        catch (OperationCanceledException late)
        {
            Console.Error.WriteLine($"cancelled {late.Message}");
            return 1;
        }
    }
}
