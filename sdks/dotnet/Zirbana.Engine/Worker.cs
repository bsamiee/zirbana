using System.Buffers;
using System.Collections.Concurrent;
using System.Diagnostics;
using System.Diagnostics.CodeAnalysis;
using System.IO.Pipelines;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Text.Json.Serialization;
using System.Threading.Channels;

namespace Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OUTCOMES]

public sealed record Outcome
{
    private Outcome(JsonNode node) => Json = node.ToJsonString();

    public static Outcome Completed { get; } = new("completed");

    internal string Json { get; }

    public static Outcome Retry(TimeSpan? delay = null, string? reason = null) => new(new JsonObject { ["retry"] = Explained(new() { ["delay"] = delay is { } length ? Line.Text(length) : null }, reason) });

    public static Outcome Failed(string? reason = null) => new(new JsonObject { ["failed"] = Explained([], reason) });

    private static JsonObject Explained(JsonObject stated, string? reason)
    {
        if (reason is not null) stated["reason"] = reason;
        return stated;
    }
}

// --- [OPTIONS]

public sealed record RetryPolicy(int? Attempts = null, TimeSpan? Initial = null, TimeSpan? Cap = null, bool Jitter = false);

public abstract record WorkerOptions
{
    public ushort Slots { get; init; } = 1;

    public TimeSpan? Timeout { get; init; }

    public TimeSpan? GracePeriod { get; init; }

    public RetryPolicy Retry { get; init; } = new();

    public string? Version { get; init; }

    public JsonSerializerOptions? Json { get; init; }

    public Action<Job<JsonElement>, Exception> Failed { get; init; } = static (job, error) => Console.Error.WriteLine($"Job {job} failed: {error}");

    private protected virtual JsonNode? Scheduled => null;

    internal JsonNode Open(JsonNode source) => Line.Stated(
        ("protocol", Protocol.Spoken),
        ("source", source),
        ("slots", Slots),
        ("worker", Line.Stated(
            ("timeout", Line.Duration(Timeout)),
            ("grace_period", Line.Duration(GracePeriod)),
            ("version", Version),
            ("schedules", Scheduled),
            ("retry", Line.Stated(
                ("attempts", Retry.Attempts),
                ("initial", Line.Duration(Retry.Initial)),
                ("cap", Line.Duration(Retry.Cap)),
                ("jitter", Retry.Jitter))))));
}

public enum MissedTimes
{
    Newest,
    All,
    Skip,
}

public sealed record Schedule(string Cron, string? Name = null, MissedTimes Missed = MissedTimes.Newest);

public sealed record WorkOptions : WorkerOptions
{
    public IReadOnlyList<Schedule> Schedules { get; init; } = [];

    private protected override JsonNode? Scheduled => Schedules is []
        ? null
        : new JsonArray([.. Schedules.Select(static schedule => Line.Stated(("cron", schedule.Cron), ("name", schedule.Name), ("missed", schedule.Missed.ToString().ToLowerInvariant())))]);
}

public readonly record struct InitialPosition
{
    private readonly string? json;

    private InitialPosition(string json) => this.json = json;

    public static InitialPosition Start => default;

    public static InitialPosition End { get; } = new("\"end\"");

    internal JsonNode Json => JsonNode.Parse(json ?? "\"start\"")!;

    public static InitialPosition At(long position)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(position);
        return new($$"""{"at":{{position}}}""");
    }
}

public sealed record SubscribeOptions : WorkerOptions
{
    public InitialPosition From { get; init; }
}

// --- [LINES]

internal static class Line
{
    internal static JsonObject Stated(params IEnumerable<(string Name, JsonNode? Value)> fields) =>
        new(from field in fields where field.Value is not null select KeyValuePair.Create(field.Name, field.Value));

    internal static JsonNode Text(TimeSpan length) => $"{length.Ticks / TimeSpan.TicksPerMicrosecond}us";

    internal static JsonNode? Duration(TimeSpan? stated, [CallerArgumentExpression(nameof(stated))] string? name = null)
    {
        if (stated is not { } length) return null;
        ArgumentOutOfRangeException.ThrowIfLessThan(length, TimeSpan.FromMicroseconds(1), name);
        return Text(length);
    }
}

internal sealed record Answer(string Delivery, int Request, JsonElement Result = default, string? Reason = null);

internal sealed record Cancellation(string Delivery, string Reason);

[JsonUnmappedMemberHandling(JsonUnmappedMemberHandling.Disallow)]
internal sealed record WorkerEvent(Job<JsonElement>? Work = null, Answer? Recorded = null, Answer? Refused = null, Cancellation? Cancel = null);

[JsonSourceGenerationOptions(JsonSerializerDefaults.Web, MaxDepth = int.MaxValue, RespectNullableAnnotations = true, RespectRequiredConstructorParameters = true)]
[JsonSerializable(typeof(WorkerEvent))]
[JsonSerializable(typeof(JsonNode))]
internal sealed partial class Exchange : JsonSerializerContext;

// --- [DELIVERIES]

public sealed record Job<TMessage>(string Id, int Attempt, DateTimeOffset Enqueued, IReadOnlyDictionary<string, string> Headers, TMessage Payload, long? Position = null)
{
    [JsonInclude, JsonRequired]
    internal string Delivery { get; init; } = "";

    internal Operations Operations
    {
        private get => field ?? throw new InvalidOperationException($"No worker delivered job {Id}, so it can neither take a step nor be suspended");
        init;
    }

    public async Task<TResult> StepAsync<TResult>(string name, Func<Task<TResult>> effect) => Operations.Read<TResult>(
        await Operations.CallAsync("step", name, async () => Operations.Node(await effect().ConfigureAwait(false))).ConfigureAwait(false));

    public async Task StepAsync(string name, Func<Task> effect) => await Operations.CallAsync("step", name, async () =>
    {
        await effect().ConfigureAwait(false);
        return null;
    }).ConfigureAwait(false);

    public async Task SleepAsync(TimeSpan duration) => await Operations.CallAsync("sleep", "sleep", delay: duration).ConfigureAwait(false);

    public async Task<TSignal> WaitAsync<TSignal>(string name, TimeSpan timeout)
    {
        JsonElement answer = await Operations.CallAsync("wait", name, delay: timeout).ConfigureAwait(false);
        return answer.ValueKind is JsonValueKind.Object ? Operations.Read<TSignal>(answer.GetProperty("signal")) : throw new TimeoutException($"No signal {name} arrived within {timeout}");
    }

    public override string ToString() => $"{Id} attempt {Attempt}";
}

internal sealed class Operations(Job<JsonElement> delivered, WorkerOptions options, ChannelWriter<JsonNode> requests)
{
    private readonly ConcurrentDictionary<int, TaskCompletionSource<Answer>> asked = new();
    private readonly ConcurrentBag<Task> calls = [];
    private readonly Lock ending = new();
    private readonly CancellationTokenSource cancellation = new();
    private readonly AsyncLocal<int?> performing = new();
    private Task cancelling = Task.CompletedTask;
    private string? over;
    private int count;

    internal async Task RunAsync<TMessage>(string source, Func<Job<TMessage>, CancellationToken, Task<Outcome>> handler)
    {
        ActivityContext.TryParse(delivered.Headers.GetValueOrDefault("traceparent"), delivered.Headers.GetValueOrDefault("tracestate"), isRemote: true, out ActivityContext sender);
        using Activity? activity = Engine.Activities.StartActivity($"process {source}", ActivityKind.Consumer, sender);
        activity?.SetTag("messaging.operation.name", "process").SetTag("messaging.destination.name", source).SetTag("messaging.message.id", delivered.Id);
        Outcome outcome;
        try
        {
            Job<TMessage> job = new(delivered.Id, delivered.Attempt, delivered.Enqueued, delivered.Headers, Read<TMessage>(delivered.Payload), delivered.Position) { Delivery = delivered.Delivery, Operations = this };
            outcome = await handler(job, cancellation.Token).ConfigureAwait(false);
        }
        catch (OperationCanceledException) when (over is not null)
        {
            outcome = Outcome.Retry();
        }
        catch (Exception error)
        {
            outcome = Outcome.Retry(reason: Explained(error));
            Report(error, activity);
        }

        await Task.WhenAll(calls).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
        string? reason;
        lock (ending)
        {
            reason = over;
            over ??= "its handler has returned";
        }

        if (reason is not null && outcome == Outcome.Completed) outcome = Outcome.Retry();
        if (reason is not "suspended") requests.TryWrite(Line.Stated(("complete", Line.Stated(("id", delivered.Id), ("delivery", delivered.Delivery), ("outcome", JsonNode.Parse(outcome.Json))))));
        await cancelling.ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
        cancellation.Dispose();
    }

    internal Task<JsonElement> CallAsync(string kind, string name, Func<Task<JsonNode?>>? effect = null, TimeSpan? delay = null)
    {
        int request = Interlocked.Increment(ref count);
        Task<JsonElement> call = PerformAsync(request, effect, Line.Stated(
            ("delivery", delivered.Delivery),
            ("request", request),
            ("within", performing.Value),
            ("operation", Line.Stated(("kind", kind), ("name", name))),
            ("delay", delay is { } length ? Line.Text(length) : null)));
        calls.Add(call);
        return call;
    }

    internal void Receive(Answer answer) => asked.GetValueOrDefault(answer.Request)?.TrySetResult(answer);

    internal void End(string reason)
    {
        lock (ending)
        {
            if (over is not null) return;
            over = reason;
            cancelling = cancellation.CancelAsync();
        }
    }

    [UnconditionalSuppressMessage("Trimming", "IL2026", Justification = "A trimmed app reads types from the resolver of its options alone, and any other type is refused by name")]
    [UnconditionalSuppressMessage("AOT", "IL3050", Justification = "An app compiled ahead of time reads types from the resolver of its options alone, and any other type is refused by name")]
    internal TValue Read<TValue>(JsonElement value) => typeof(TValue) == typeof(JsonElement) ? (TValue)(object)value : value.Deserialize<TValue>(options.Json)!;

    [UnconditionalSuppressMessage("Trimming", "IL2026", Justification = "A trimmed app reads types from the resolver of its options alone, and any other type is refused by name")]
    [UnconditionalSuppressMessage("AOT", "IL3050", Justification = "An app compiled ahead of time reads types from the resolver of its options alone, and any other type is refused by name")]
    internal JsonNode? Node<TValue>(TValue value) => JsonSerializer.SerializeToNode(value, options.Json);

    private static string Explained(Exception error) => $"{error.GetType()}: {error.Message}";

    private async Task<JsonElement> PerformAsync(int request, Func<Task<JsonNode?>>? effect, JsonObject call)
    {
        try
        {
            JsonElement recorded = await AskAsync(request, call.DeepClone()).ConfigureAwait(false);
            if (effect is null || recorded.ValueKind is not JsonValueKind.Undefined) return recorded;
            performing.Value = request;
            call["result"] = await effect().ConfigureAwait(false);
            return await AskAsync(request, call).ConfigureAwait(false);
        }
        catch (Exception error)
        {
            if (over is null) requests.TryWrite(Line.Stated(("failed", Line.Stated(("delivery", delivered.Delivery), ("request", request), ("reason", Explained(error))))));
            throw;
        }
    }

    private async Task<JsonElement> AskAsync(int request, JsonNode call)
    {
        if (over is { } reason) throw new OperationCanceledException($"The attempt is over: {reason}");
        TaskCompletionSource<Answer> received = asked[request] = new(TaskCreationOptions.RunContinuationsAsynchronously);
        requests.TryWrite(Line.Stated(("ask", call)));
        Answer answer = await received.Task.WaitAsync(cancellation.Token).ConfigureAwait(false);
        return answer.Reason is { } refusal ? throw new EngineException(refusal) : answer.Result;
    }

    private void Report(Exception error, Activity? activity)
    {
        activity?.AddException(error).SetStatus(ActivityStatusCode.Error);
        try
        {
            options.Failed(delivered, error);
        }
        catch (Exception unreported)
        {
            requests.TryComplete(new AggregateException($"Job {delivered} failed, and so did the report of it", error, unreported));
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

public sealed partial class Engine
{
    internal static readonly ActivitySource Activities = new("Zirbana");

    public Task WorkAsync(IJobReceiver queue, Func<Job<JsonElement>, CancellationToken, Task> handler, WorkOptions? options = null, CancellationToken stopping = default) =>
        WorkAsync(queue, Completing(handler), options, stopping);

    public Task WorkAsync(IJobReceiver queue, Func<Job<JsonElement>, CancellationToken, Task<Outcome>> handler, WorkOptions? options = null, CancellationToken stopping = default) =>
        ServeAsync((queue.Store, queue.Name, queue.Url, queue.PoolUrl), null, handler, options ?? new(), stopping);

    public Task WorkAsync<TConnection, TMessage>(
        MessageConnection<TConnection, TMessage> queue, Func<Job<TMessage>, CancellationToken, Task> handler, WorkOptions? options = null, CancellationToken stopping = default)
        where TConnection : IJobReceiver =>
        WorkAsync(queue, Completing(handler), options, stopping);

    public Task WorkAsync<TConnection, TMessage>(
        MessageConnection<TConnection, TMessage> queue, Func<Job<TMessage>, CancellationToken, Task<Outcome>> handler, WorkOptions? options = null, CancellationToken stopping = default)
        where TConnection : IJobReceiver =>
        ServeAsync((queue.Store, queue.Name, queue.Connection.Url, queue.Connection.PoolUrl), null, handler, options ?? new(), stopping);

    public Task SubscribeAsync(StreamConnection stream, string name, Func<Job<JsonElement>, CancellationToken, Task> handler, SubscribeOptions? options = null, CancellationToken stopping = default) =>
        SubscribeAsync<JsonElement>(new(stream), name, Completing(handler), options, stopping);

    public Task SubscribeAsync(StreamConnection stream, string name, Func<Job<JsonElement>, CancellationToken, Task<Outcome>> handler, SubscribeOptions? options = null, CancellationToken stopping = default) =>
        SubscribeAsync<JsonElement>(new(stream), name, handler, options, stopping);

    public Task SubscribeAsync<TMessage>(MessageConnection<StreamConnection, TMessage> stream, string name, Func<Job<TMessage>, CancellationToken, Task> handler, SubscribeOptions? options = null, CancellationToken stopping = default) =>
        SubscribeAsync(stream, name, Completing(handler), options, stopping);

    public Task SubscribeAsync<TMessage>(
        MessageConnection<StreamConnection, TMessage> stream, string name, Func<Job<TMessage>, CancellationToken, Task<Outcome>> handler, SubscribeOptions? options = null, CancellationToken stopping = default)
    {
        (StreamConnection source, SubscribeOptions stated) = (stream.Connection, options ?? new());
        return ServeAsync((source.Store, source.Name, source.Url, source.PoolUrl), Line.Stated(("name", $"{source.App}/{name}"), ("from", stated.From.Json)), handler, stated, stopping);
    }

    private static Func<Job<TMessage>, CancellationToken, Task<Outcome>> Completing<TMessage>(Func<Job<TMessage>, CancellationToken, Task> handler) => async (job, cancelled) =>
    {
        await handler(job, cancelled).ConfigureAwait(false);
        return Outcome.Completed;
    };

    private async Task ServeAsync<TMessage>(
        (string Store, string Name, Secret Url, Secret PoolUrl) source, JsonNode? group, Func<Job<TMessage>, CancellationToken, Task<Outcome>> handler, WorkerOptions options, CancellationToken stopping)
    {
        if (stopping.IsCancellationRequested) return;
        if (source.Store is not "postgres") throw new NotSupportedException($"{source.Name} is on {source.Store}, which has no worker");
        Channel<JsonNode> requests = Channel.CreateUnbounded<JsonNode>();
        requests.Writer.TryWrite(options.Open(Line.Stated(("url", (string)source.Url), ("pool_url", (string)source.PoolUrl), ("name", source.Name), ("group", group))));
        Dictionary<string, (Task Attempt, Operations Operations)> held = [];
        (bool drained, string line, JsonException? unreadable) = (false, "", null);
        ProcessExitStatus ended;
        Process child = Attach("work");
        Task sending = SendAsync(child.StandardInput.BaseStream, requests.Reader);
        try
        {
            using CancellationTokenRegistration drain = stopping.Register(() => requests.Writer.TryWrite("shutdown"));
            await foreach (string read in LinesAsync(child.StandardOutput.BaseStream).ConfigureAwait(false))
            {
                line = read;
                drained = line is "\"shutdown\"";
                if (drained) break;
                switch (JsonSerializer.Deserialize(line, Exchange.Default.WorkerEvent))
                {
                    case { Work: { } job }:
                        foreach ((string delivery, (Task attempt, _)) in held)
                        {
                            if (attempt.IsCompleted) held.Remove(delivery);
                        }

                        Operations operations = new(job, options, requests.Writer);
                        held[job.Delivery] = (Task.Run(() => operations.RunAsync(source.Name, handler), CancellationToken.None), operations);
                        break;
                    case { Recorded: var recorded, Refused: var refused } when (recorded ?? refused) is { } answer:
                        held.GetValueOrDefault(answer.Delivery).Operations?.Receive(answer);
                        break;
                    case { Cancel: { } cancelled }:
                        held.GetValueOrDefault(cancelled.Delivery).Operations?.End(cancelled.Reason);
                        break;
                    default:
                        throw new JsonException("The line holds no event of the worker protocol");
                }
            }
        }
        catch (JsonException error)
        {
            unreadable = error;
            child.Signal(PosixSignal.SIGTERM);
        }
        finally
        {
            foreach ((_, Operations operations) in held.Values)
            {
                operations.End(drained ? "shutdown" : "lost");
            }

            await Task.WhenAll(held.Values.Select(static entry => entry.Attempt)).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
            requests.Writer.TryComplete();
            await sending.ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
            ended = await EndAsync(child).ConfigureAwait(false);
        }

        await sending.ConfigureAwait(false);
        if (drained && ended.ExitCode is 0) return;
        if (unreadable is not null) throw new EngineException($"The worker of {source.Name} wrote a line this package cannot read: {line}", unreadable);
        string end = ended.Signal is { } signal ? $"was ended by {signal}" : $"ended with status {ended.ExitCode}";
        throw new EngineException($"The worker of {source.Name} {end}. The engine writes its own failures to standard error");
    }

    private static async IAsyncEnumerable<string> LinesAsync(Stream output)
    {
        PipeReader reader = PipeReader.Create(output);
        for (ReadResult read = default; !read.IsCompleted;)
        {
            read = await reader.ReadAsync(CancellationToken.None).ConfigureAwait(false);
            ReadOnlySequence<byte> rest = read.Buffer;
            while (rest.PositionOf((byte)'\n') is { } end)
            {
                yield return Encoding.UTF8.GetString(rest.Slice(0, end));
                rest = rest.Slice(rest.GetPosition(1, end));
            }

            reader.AdvanceTo(rest.Start, rest.End);
        }
    }

    private static async Task SendAsync(Stream input, ChannelReader<JsonNode> requests)
    {
        using (input)
        {
            try
            {
                await JsonSerializer.SerializeAsyncEnumerable(input, requests.ReadAllAsync(CancellationToken.None), Exchange.Default.JsonNode, topLevelValues: true, CancellationToken.None).ConfigureAwait(false);
            }
            catch (IOException)
            {
            }
        }
    }
}
