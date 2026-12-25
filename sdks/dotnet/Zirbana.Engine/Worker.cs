using System.Diagnostics;
using System.Runtime.CompilerServices;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Text.Json.Serialization;
using System.Threading.Channels;

namespace Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

public sealed record Job(string Id, int Attempt, DateTimeOffset Enqueued, IReadOnlyDictionary<string, string> Headers, JsonElement Payload)
{
    [JsonInclude]
    internal string Delivery { get; init; } = "";

    public override string ToString() => $"{Id} attempt {Attempt}";
}

public sealed record Outcome
{
    private Outcome(JsonNode node) => Json = node.ToJsonString();

    public static Outcome Completed { get; } = new("completed");

    internal string Json { get; }

    public static Outcome Retry(TimeSpan? delay = null, string? reason = null) => new(new JsonObject { ["retry"] = new JsonObject { ["delay"] = Duration(delay), ["reason"] = reason } });

    public static Outcome Failed(string? reason = null) => new(new JsonObject { ["failed"] = new JsonObject { ["reason"] = reason } });

    internal static JsonNode? Duration(TimeSpan? stated, [CallerArgumentExpression(nameof(stated))] string? name = null)
    {
        if (stated is not { } length) return null;
        ArgumentOutOfRangeException.ThrowIfLessThan(length, TimeSpan.FromMicroseconds(1), name);
        return $"{length.Ticks / TimeSpan.TicksPerMicrosecond}us";
    }
}

public sealed record RetryPolicy(int? Attempts = null, TimeSpan? Initial = null, TimeSpan? Cap = null, bool Jitter = false);

public sealed record WorkerOptions
{
    public ushort Slots { get; init; } = 1;

    public TimeSpan? Timeout { get; init; }

    public TimeSpan? GracePeriod { get; init; }

    public RetryPolicy Retry { get; init; } = new();

    public string? Version { get; init; }

    public Action<Job, Exception> Failed { get; init; } = static (job, error) => Console.Error.WriteLine($"Job {job} failed: {error}");

    internal JsonNode Open(IJobReceiver queue) => Stated(
        ("source", Stated(("url", (string)queue.Url), ("pool_url", (string)queue.PoolUrl), ("name", queue.Name))),
        ("slots", Slots),
        ("worker", Stated(
            ("timeout", Outcome.Duration(Timeout)),
            ("grace_period", Outcome.Duration(GracePeriod)),
            ("version", Version),
            ("retry", Stated(
                ("attempts", Retry.Attempts),
                ("initial", Outcome.Duration(Retry.Initial)),
                ("cap", Outcome.Duration(Retry.Cap)),
                ("jitter", Retry.Jitter))))));

    private static JsonObject Stated(params IEnumerable<(string Name, JsonNode? Value)> fields) =>
        new(from field in fields where field.Value is not null select KeyValuePair.Create(field.Name, field.Value));
}

[JsonSourceGenerationOptions(JsonSerializerDefaults.Web, MaxDepth = int.MaxValue)]
[JsonSerializable(typeof(Job))]
[JsonSerializable(typeof(JsonElement))]
[JsonSerializable(typeof(JsonNode))]
internal sealed partial class Exchange : JsonSerializerContext;

// --- [OPERATIONS] ----------------------------------------------------------------------

public sealed partial class Engine
{
    private static readonly ActivitySource Activities = new("Zirbana");

    public Task WorkAsync(IJobReceiver queue, Func<Job, CancellationToken, Task> handler, WorkerOptions? options = null, CancellationToken stopping = default) => WorkAsync(
        queue,
        async (job, cancelled) =>
        {
            await handler(job, cancelled).ConfigureAwait(false);
            return Outcome.Completed;
        },
        options,
        stopping);

    public async Task WorkAsync(IJobReceiver queue, Func<Job, CancellationToken, Task<Outcome>> handler, WorkerOptions? options = null, CancellationToken stopping = default)
    {
        if (stopping.IsCancellationRequested) return;
        WorkerOptions stated = options ?? new();
        Channel<JsonNode> requests = Channel.CreateUnbounded<JsonNode>();
        requests.Writer.TryWrite(queue.Store is "postgres" ? stated.Open(queue) : throw new NotSupportedException($"Queue {queue.Name} is on {queue.Store}, which has no worker"));
        Dictionary<string, (Task Attempt, CancellationTokenSource Cancellation)> held = [];
        (bool drained, JsonException? unreadable) = (false, null);
        ProcessExitStatus ended;
        Process child = Attach("work");
        Task sending = SendAsync(child.StandardInput.BaseStream, requests.Reader);
        try
        {
            using CancellationTokenRegistration drain = stopping.Register(() => requests.Writer.TryWrite("shutdown"));
            await foreach (JsonElement message in JsonSerializer.DeserializeAsyncEnumerable(child.StandardOutput.BaseStream, Exchange.Default.JsonElement, topLevelValues: true, CancellationToken.None).ConfigureAwait(false))
            {
                drained = message.ValueKind is JsonValueKind.String;
                if (drained) break;
                if (message.TryGetProperty("work", out JsonElement work))
                {
                    foreach (string settled in held.Where(static entry => entry.Value.Attempt.IsCompleted).Select(static entry => entry.Key))
                    {
                        held.Remove(settled);
                    }

                    Job job = work.Deserialize(Exchange.Default.Job)!;
                    CancellationTokenSource cancellation = new();
                    held[job.Delivery] = (Task.Run(() => AttemptAsync(queue, job, handler, stated.Failed, requests.Writer, cancellation.Token), CancellationToken.None), cancellation);
                }
                else if (held.TryGetValue(message.GetProperty("cancel").GetProperty("delivery").GetString()!, out (Task Attempt, CancellationTokenSource Cancellation) running))
                {
                    _ = running.Cancellation.CancelAsync();
                }
            }
        }
        catch (JsonException error)
        {
            unreadable = error;
        }
        finally
        {
            await Task.WhenAll(held.Values.Select(static entry => Task.WhenAll(entry.Attempt, entry.Cancellation.CancelAsync()))).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
            requests.Writer.TryComplete();
            await sending.ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
            ended = await EndAsync(child).ConfigureAwait(false);
        }

        await sending.ConfigureAwait(false);
        if (drained && ended.ExitCode is 0) return;
        throw new EngineException(
            ended.Signal is { } signal
                ? $"The worker of queue {queue.Name} was ended by {signal}"
                : $"The worker of queue {queue.Name} ended with status {ended.ExitCode}. It wrote the cause to standard error",
            unreadable);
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

    private static async Task AttemptAsync(
        IJobReceiver queue, Job job, Func<Job, CancellationToken, Task<Outcome>> handler, Action<Job, Exception> failed, ChannelWriter<JsonNode> requests, CancellationToken cancelled)
    {
        ActivityContext.TryParse(job.Headers.GetValueOrDefault("traceparent"), job.Headers.GetValueOrDefault("tracestate"), isRemote: true, out ActivityContext sender);
        using Activity? activity = Activities.StartActivity($"process {queue.Name}", ActivityKind.Consumer, sender);
        activity?.SetTag("messaging.operation.name", "process").SetTag("messaging.destination.name", queue.Name).SetTag("messaging.message.id", job.Id);
        string outcome;
        try
        {
            outcome = (await handler(job, cancelled).ConfigureAwait(false)).Json;
        }
        catch (Exception error)
        {
            outcome = Outcome.Retry(reason: $"{error.GetType()}: {error.Message}").Json;
            activity?.AddException(error).SetStatus(ActivityStatusCode.Error);
            try
            {
                failed(job, error);
            }
            catch (Exception unreported)
            {
                requests.TryComplete(new AggregateException($"Job {job} failed, and so did the report of it", error, unreported));
            }
        }

        requests.TryWrite(new JsonObject { ["complete"] = new JsonObject { ["id"] = job.Id, ["delivery"] = job.Delivery, ["outcome"] = JsonNode.Parse(outcome) } });
    }
}
