using System.Collections.Concurrent;
using System.Diagnostics;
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

    public static Outcome Failed { get; } = new("failed");

    internal string Json { get; }

    public static Outcome Retry(TimeSpan? delay = null) => new(new JsonObject { ["retry"] = new JsonObject { ["delay"] = Duration(delay) } });

    internal static JsonNode? Duration(TimeSpan? stated)
    {
        if (stated is not { } length) return null;
        ArgumentOutOfRangeException.ThrowIfLessThan(length, TimeSpan.FromMicroseconds(1), nameof(stated));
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

[JsonSourceGenerationOptions(JsonSerializerDefaults.Web)]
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
        WorkerOptions stated = options ?? new();
        ConcurrentDictionary<string, CancellationTokenSource> running = [];
        Channel<JsonNode> requests = Channel.CreateUnbounded<JsonNode>();
        requests.Writer.TryWrite(queue.Store is "postgres" ? stated.Open(queue) : throw new NotSupportedException($"Queue {queue.Name} is on {queue.Store}, which has no worker"));
        using Process child = Attach("work");
        Task writing = JsonSerializer.SerializeAsyncEnumerable(child.StandardInput.BaseStream, requests.Reader.ReadAllAsync(CancellationToken.None), Exchange.Default.JsonNode, topLevelValues: true, CancellationToken.None);
        using CancellationTokenRegistration drain = stopping.Register(() => requests.Writer.TryWrite("shutdown"));
        try
        {
            await Parallel.ForEachAsync(Deliveries(child, running), new ParallelOptions { MaxDegreeOfParallelism = stated.Slots + 1 }, async (job, _) =>
            {
                Outcome outcome = await AttemptAsync(queue, job, handler, stated.Failed, running[job.Delivery].Token).ConfigureAwait(false);
                running.TryRemove(job.Delivery, out CancellationTokenSource? _);
                requests.Writer.TryWrite(new JsonObject { ["complete"] = new JsonObject { ["id"] = job.Id, ["delivery"] = job.Delivery, ["outcome"] = JsonNode.Parse(outcome.Json) } });
            }).ConfigureAwait(false);
        }
        finally
        {
            requests.Writer.Complete();
            await writing.ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
            child.StandardInput.BaseStream.Dispose();
            await child.WaitForExitAsync(CancellationToken.None).ConfigureAwait(false);
        }

        if (child.ExitCode is not 0) throw new EngineException($"The worker of queue {queue.Name} ended with status {child.ExitCode}. It wrote the cause to standard error");
    }

    private static async IAsyncEnumerable<Job> Deliveries(Process child, ConcurrentDictionary<string, CancellationTokenSource> running)
    {
        try
        {
            await foreach (JsonElement message in JsonSerializer.DeserializeAsyncEnumerable(child.StandardOutput.BaseStream, Exchange.Default.JsonElement, topLevelValues: true).ConfigureAwait(false))
            {
                if (message.ValueKind is JsonValueKind.String) yield break;
                if (message.TryGetProperty("work", out JsonElement work))
                {
                    Job job = work.Deserialize(Exchange.Default.Job)!;
                    running[job.Delivery] = new();
                    yield return job;
                }
                else if (running.TryGetValue(message.GetProperty("cancel").GetProperty("delivery").GetString()!, out CancellationTokenSource? cancelled))
                {
                    await cancelled.CancelAsync().ConfigureAwait(false);
                }
            }
        }
        finally
        {
            await Task.WhenAll(running.Values.Select(static cancelled => cancelled.CancelAsync())).ConfigureAwait(false);
        }
    }

    private static async Task<Outcome> AttemptAsync(IJobReceiver queue, Job job, Func<Job, CancellationToken, Task<Outcome>> handler, Action<Job, Exception> failed, CancellationToken cancelled)
    {
        using Activity? activity = Activities.StartActivity($"process {queue.Name}", ActivityKind.Consumer, job.Headers.GetValueOrDefault("traceparent"));
        activity?.SetTag("messaging.operation.name", "process").SetTag("messaging.destination.name", queue.Name).SetTag("messaging.message.id", job.Id);
        try
        {
            return await handler(job, cancelled).ConfigureAwait(false);
        }
        catch (Exception error)
        {
            activity?.AddException(error).SetStatus(ActivityStatusCode.Error);
            failed(job, error);
            return Outcome.Retry();
        }
    }
}
