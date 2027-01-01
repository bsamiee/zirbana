using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;
using Zirbana.Operations;

namespace Zirbana;

// --- [OPERATIONS] ----------------------------------------------------------------------

public sealed partial class Engine
{
    public async Task<OperationResult<TOutput>> InvokeAsync<TInput, TOutput>(
        Operation<TInput, TOutput> operation, TInput input, IProgress<Progress>? progress = null, Backend? definition = null, CancellationToken cancellationToken = default)
    {
        cancellationToken.ThrowIfCancellationRequested();
        ProcessStartInfo command = Command("--progress", progress is null ? "none" : "json", "internal", "operation", operation.Name);
        command.RedirectStandardInput = true;
        command.RedirectStandardOutput = true;
        command.RedirectStandardError = true;
        using System.Diagnostics.Process engine = System.Diagnostics.Process.Start(command)!;
        await using CancellationTokenRegistration interruption = cancellationToken.Register(() => engine.Signal(PosixSignal.SIGTERM));
        Task<string> returning = engine.StandardOutput.ReadToEndAsync(CancellationToken.None);
        Task<(string Diagnostics, RunFollowInput? Follow)> reporting = ReadProgressAsync(engine.StandardError, progress, FindRun(input), cancellationToken);
        Task<Exception?> sending = SendAsync(engine.StandardInput.BaseStream, input, definition, cancellationToken);
        await Task.WhenAll(returning, SignalFailureAsync(engine, reporting), SignalFailureAsync(engine, sending)).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
        ProcessExitStatus status = await engine.WaitForExitStatusAsync(CancellationToken.None).ConfigureAwait(false);
        Exception? unsent = await sending.ConfigureAwait(false);
        (string diagnostics, RunFollowInput? follow) = await reporting.ConfigureAwait(false);
        string returned = await returning.ConfigureAwait(false);
        try
        {
            return JsonSerializer.Deserialize(returned, OperationJson.Default.Options.GetTypeInfo<OperationResult<TOutput>>()) ?? throw new JsonException();
        }
        catch (Exception unread) when (unread is JsonException or NotSupportedException)
        {
            EngineException failure = new($"Operation {operation.Name}", status, unsent is null ? unread : new AggregateException(unsent, unread), diagnostics.TrimEnd(), follow);
            throw cancellationToken.IsCancellationRequested ? new OperationCanceledException(failure.Message, failure, cancellationToken) : failure;
        }
    }

    public Task<OperationResult<JsonElement>> InvokeAsync(SuggestedCall call, IProgress<Progress>? progress = null, Backend? definition = null, CancellationToken cancellationToken = default)
    {
        JsonElement stated = JsonSerializer.SerializeToElement(call, OperationJson.Default.Options.GetTypeInfo<SuggestedCall>());
        return stated.TryGetProperty("name"u8, out JsonElement name)
            ? InvokeAsync(new Operation<JsonElement, JsonElement>(name.GetString()!), stated.GetProperty("arguments"u8), progress, definition, cancellationToken)
            : Task.FromException<OperationResult<JsonElement>>(new NotSupportedException("A newer engine suggests a call that this version does not know. The message of the failure names its command"));
    }

    // --- [PROCESS]

    private static async Task SignalFailureAsync(System.Diagnostics.Process engine, Task exchange)
    {
        await exchange.ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
        if (exchange.IsFaulted) engine.Signal(PosixSignal.SIGTERM);
    }

    private static async Task<Exception?> SendAsync<TInput>(System.IO.Stream engine, TInput input, Backend? definition, CancellationToken cancellationToken)
    {
        try
        {
            await using (engine)
            {
                JsonNode request = JsonSerializer.SerializeToNode(input, OperationJson.Default.Options.GetTypeInfo<TInput>())!;
                if (definition is not null) (request["in"] ??= new JsonObject())["definition"] = JsonSerializer.SerializeToNode(definition, OperationJson.Default.Options.GetTypeInfo<Backend>());
                await engine.WriteAsync(System.Text.Encoding.UTF8.GetBytes(request.ToJsonString()), cancellationToken).ConfigureAwait(false);
                return null;
            }
        }
        catch (Exception unsent) when (unsent is System.IO.IOException || unsent is OperationCanceledException && cancellationToken.IsCancellationRequested)
        {
            return unsent;
        }
    }

    // --- [PROGRESS]

    private static async Task<(string Diagnostics, RunFollowInput? Follow)> ReadProgressAsync(System.IO.StreamReader engine, IProgress<Progress>? progress, RunFollowInput? follow, CancellationToken cancellationToken)
    {
        if (progress is null) return (await engine.ReadToEndAsync(CancellationToken.None).ConfigureAwait(false), follow);
        StringBuilder diagnostics = new();
        try
        {
            while (await engine.ReadLineAsync(CancellationToken.None).ConfigureAwait(false) is { } line)
            {
                if (!line.StartsWith(OperationJson.ProgressPrefix, StringComparison.Ordinal)) diagnostics.AppendLine(line);
                else if (ReadChange(line.AsSpan(OperationJson.ProgressPrefix.Length)) is { } change) follow = Follow(follow, change, TryReport(progress, change, cancellationToken));
            }

            return (diagnostics.ToString(), follow);
        }
        finally
        {
            await engine.BaseStream.CopyToAsync(System.IO.Stream.Null, CancellationToken.None).ConfigureAwait(false);
        }
    }

    private static RunFollowInput? FindRun<TInput>(TInput input) => input switch
    {
        RunFollowInput follow => follow,
        RunCancelInput cancel => new() { Id = cancel.Id, Environment = cancel.Environment, After = cancel.After },
        RunResumeInput resume => new() { Id = resume.Id, Environment = resume.Environment, After = resume.After },
        _ => null,
    };

    private static RunFollowInput? Follow(RunFollowInput? follow, Progress change, bool isReported) => (change, follow) switch
    {
        (ProgressRun run, _) => new() { Id = run.Id, Environment = run.Environment, After = follow?.After },
        (ProgressRunEvent entry, { } run) when isReported && entry.Id == run.Id && entry.Sequence == run.After.GetValueOrDefault() + 1 => run with { After = entry.Sequence },
        _ => follow,
    };

    private static bool TryReport(IProgress<Progress> progress, Progress change, CancellationToken cancellationToken)
    {
        try
        {
            progress.Report(change);
            return true;
        }
        catch (OperationCanceledException) when (cancellationToken.IsCancellationRequested)
        {
            return false;
        }
    }

    private static Progress? ReadChange(ReadOnlySpan<char> line)
    {
        try
        {
            return JsonSerializer.Deserialize(line, OperationJson.Default.Progress);
        }
        catch (Exception unread) when (unread is JsonException or NotSupportedException)
        {
            return null;
        }
    }
}
