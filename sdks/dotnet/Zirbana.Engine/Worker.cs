using System.Buffers;
using System.Diagnostics;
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

public sealed record Job(string Id, int Attempt, DateTimeOffset Enqueued, IReadOnlyDictionary<string, string> Headers, JsonElement Payload)
{
    [JsonInclude, JsonRequired]
    internal string Delivery { get; init; } = "";

    public override string ToString() => $"{Id} attempt {Attempt}";
}

public sealed record Outcome
{
    private Outcome(JsonNode node) => Json = node.ToJsonString();

    public static Outcome Completed { get; } = new("completed");

    internal string Json { get; }

    public static Outcome Retry(TimeSpan? delay = null, string? reason = null) => new( new JsonObject { ["retry"] = Explained(new() { ["delay"] = Duration(delay, TimeSpan.Zero) }, reason) });

    public static Outcome Failed(string? reason = null) => new(new JsonObject { ["failed"] = Explained([], reason) });

    private static JsonObject Explained(JsonObject stated, string? reason)
    {
        if (reason is not null) stated["reason"] = reason;
        return stated;
    }

    internal static JsonNode? Duration(TimeSpan? stated, TimeSpan? least = null, [CallerArgumentExpression(nameof(stated))] string? name = null)
    {
        if (stated is not { } length) return null;
        ArgumentOutOfRangeException.ThrowIfLessThan(length, least ?? TimeSpan.FromMicroseconds(1), name);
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
        ("protocol", Protocol.Spoken),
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

internal sealed record Cancellation(string Delivery);

[JsonUnmappedMemberHandling(JsonUnmappedMemberHandling.Disallow)]
internal sealed record WorkerEvent(Job? Work = null, Cancellation? Cancel = null);

[JsonSourceGenerationOptions(JsonSerializerDefaults.Web, MaxDepth = int.MaxValue, RespectNullableAnnotations = true, RespectRequiredConstructorParameters = true)]
[JsonSerializable(typeof(WorkerEvent))]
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
                        foreach ((string delivery, (Task attempt, CancellationTokenSource source)) in held)
                        {
                            if (!attempt.IsCompleted) continue;
                            held.Remove(delivery);
                            source.Dispose();
                        }

                        CancellationTokenSource cancellation = new();
                        held[job.Delivery] = (Task.Run(() => AttemptAsync(queue, job, handler, stated.Failed, requests.Writer, cancellation.Token), CancellationToken.None), cancellation);
                        break;
                    case { Cancel.Delivery: var cancelled }:
                        if (held.TryGetValue(cancelled, out (Task Attempt, CancellationTokenSource Cancellation) running))
                        {
                            held[cancelled] = running with { Attempt = Task.WhenAll(running.Attempt, running.Cancellation.CancelAsync()) };
                        }

                        break;
                    default:
                        throw new JsonException("The line holds neither work nor a cancellation");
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
            await Task.WhenAll(held.Values.Select(static entry => Task.WhenAll(entry.Attempt, entry.Cancellation.CancelAsync()))).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
            foreach ((_, CancellationTokenSource source) in held.Values)
            {
                source.Dispose();
            }

            requests.Writer.TryComplete();
            await sending.ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
            ended = await EndAsync(child).ConfigureAwait(false);
        }

        await sending.ConfigureAwait(false);
        if (drained && ended.ExitCode is 0) return;
        if (unreadable is not null) throw new EngineException($"The worker of queue {queue.Name} wrote a line this package cannot read: {line}", unreadable);
        string end = ended.Signal is { } signal ? $"was ended by {signal}" : $"ended with status {ended.ExitCode}";
        throw new EngineException($"The worker of queue {queue.Name} {end}. The engine writes its own failures to standard error");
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
            if (cancelled.IsCancellationRequested && outcome == Outcome.Completed.Json) outcome = Outcome.Retry().Json;
        }
        catch (OperationCanceledException) when (cancelled.IsCancellationRequested)
        {
            outcome = Outcome.Retry().Json;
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
