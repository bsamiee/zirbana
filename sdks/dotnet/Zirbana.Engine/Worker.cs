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

    internal JsonNode Open(JsonNode source) => WorkerJson.Fields(
        ("protocol", Protocol.Spoken),
        ("source", source),
        ("slots", Slots),
        ("worker", WorkerJson.Fields(
            ("timeout", WorkerJson.PositiveDuration(Timeout)),
            ("grace_period", WorkerJson.PositiveDuration(GracePeriod)),
            ("version", Version),
            ("schedules", Scheduled),
            ("retry", WorkerJson.Fields(
                ("attempts", Retry.Attempts),
                ("initial", WorkerJson.PositiveDuration(Retry.Initial)),
                ("cap", WorkerJson.PositiveDuration(Retry.Cap)),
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
        : new JsonArray([.. Schedules.Select(static schedule => WorkerJson.Fields(("cron", schedule.Cron), ("name", schedule.Name), ("missed", schedule.Missed.ToString().ToLowerInvariant())))]);
}

public readonly record struct InitialPosition
{
    private readonly string? _json;

    private InitialPosition(string json) => _json = json;

    public static InitialPosition Start => default;

    public static InitialPosition End { get; } = new("\"end\"");

    internal JsonNode Json => JsonNode.Parse(_json ?? "\"start\"")!;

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

// --- [PROTOCOL]

internal sealed record Answer(string Delivery, int Request, JsonElement Result = default, string? Step = null, EffectReservation? Effect = null);

internal sealed record Refusal(string Delivery, int Request, string Reason);

internal sealed record EffectReservation(string Key, bool Unknown, string? Receipt = null);

[JsonConverter(typeof(JsonStringEnumConverter<CancellationReason>))]
internal enum CancellationReason { Lost, Shutdown, Suspended, Timeout }

internal sealed record Cancellation(string Delivery, CancellationReason Reason);

[JsonUnmappedMemberHandling(JsonUnmappedMemberHandling.Disallow)]
internal sealed record WorkerEvent(Job<JsonElement>? Work = null, Answer? Recorded = null, Refusal? Refused = null, Cancellation? Cancel = null);

[JsonSourceGenerationOptions(JsonSerializerDefaults.Web, MaxDepth = int.MaxValue, RespectNullableAnnotations = true, RespectRequiredConstructorParameters = true)]
[JsonSerializable(typeof(WorkerEvent))]
[JsonSerializable(typeof(JsonNode))]
internal sealed partial class WorkerJson : JsonSerializerContext
{
    internal static JsonObject Fields(params IEnumerable<(string Name, JsonNode? Value)> fields) =>
        new(from field in fields where field.Value is not null select KeyValuePair.Create(field.Name, field.Value));

    internal static string? Microseconds(TimeSpan? duration) => duration is { } value ? $"{value.Ticks / TimeSpan.TicksPerMicrosecond}us" : null;

    internal static JsonNode? PositiveDuration(TimeSpan? stated, [CallerArgumentExpression(nameof(stated))] string? name = null)
    {
        if (stated is not { } length) return null;
        ArgumentOutOfRangeException.ThrowIfLessThan(length, TimeSpan.FromMicroseconds(1), name);
        return Microseconds(length);
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

public sealed partial class Engine
{
    public Task WorkAsync(IJobReceiver queue, Func<Job<JsonElement>, CancellationToken, Task> handler, WorkOptions? options = null, CancellationToken stopping = default) =>
        WorkAsync(queue, CompleteAfter(handler), options, stopping);

    public Task WorkAsync(IJobReceiver queue, Func<Job<JsonElement>, CancellationToken, Task<Outcome>> handler, WorkOptions? options = null, CancellationToken stopping = default) =>
        WorkAsync<IJobReceiver, JsonElement>(new(queue), handler, options, stopping);

    public Task WorkAsync<TConnection, TMessage>(
        MessageConnection<TConnection, TMessage> queue, Func<Job<TMessage>, CancellationToken, Task> handler, WorkOptions? options = null, CancellationToken stopping = default)
        where TConnection : IJobReceiver =>
        WorkAsync(queue, CompleteAfter(handler), options, stopping);

    public Task WorkAsync<TConnection, TMessage>(
        MessageConnection<TConnection, TMessage> queue, Func<Job<TMessage>, CancellationToken, Task<Outcome>> handler, WorkOptions? options = null, CancellationToken stopping = default)
        where TConnection : IJobReceiver =>
        ServeAsync((queue.Store, queue.Name, queue.Connection.Url, queue.Connection.PoolUrl), null, handler, options ?? new(), stopping);

    public Task SubscribeAsync(StreamConnection stream, string name, Func<Job<JsonElement>, CancellationToken, Task> handler, SubscribeOptions? options = null, CancellationToken stopping = default) =>
        SubscribeAsync<JsonElement>(new(stream), name, CompleteAfter(handler), options, stopping);

    public Task SubscribeAsync(StreamConnection stream, string name, Func<Job<JsonElement>, CancellationToken, Task<Outcome>> handler, SubscribeOptions? options = null, CancellationToken stopping = default) =>
        SubscribeAsync<JsonElement>(new(stream), name, handler, options, stopping);

    public Task SubscribeAsync<TMessage>(MessageConnection<StreamConnection, TMessage> stream, string name, Func<Job<TMessage>, CancellationToken, Task> handler, SubscribeOptions? options = null, CancellationToken stopping = default) =>
        SubscribeAsync(stream, name, CompleteAfter(handler), options, stopping);

    public Task SubscribeAsync<TMessage>(
        MessageConnection<StreamConnection, TMessage> stream, string name, Func<Job<TMessage>, CancellationToken, Task<Outcome>> handler, SubscribeOptions? options = null, CancellationToken stopping = default)
    {
        (StreamConnection source, SubscribeOptions stated) = (stream.Connection, options ?? new());
        return ServeAsync((source.Store, source.Name, source.Url, source.PoolUrl), WorkerJson.Fields(("name", $"{source.App}/{name}"), ("from", stated.From.Json)), handler, stated, stopping);
    }

    private static Func<Job<TMessage>, CancellationToken, Task<Outcome>> CompleteAfter<TMessage>(Func<Job<TMessage>, CancellationToken, Task> handler) => async (job, cancelled) =>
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
        requests.Writer.TryWrite(options.Open(WorkerJson.Fields(("url", (string)source.Url), ("pool_url", (string)source.PoolUrl), ("name", source.Name), ("group", group))));
        Dictionary<string, (Task Handler, JobAttempt Attempt)> deliveries = new(StringComparer.Ordinal);
        (bool drained, string line, JsonException? unreadable) = (false, "", null);
        ProcessExitStatus ended;
        Process child = Attach("work");
        PipeReader output = PipeReader.Create(child.StandardOutput.BaseStream, new(leaveOpen: true));
        Task sending = SendAsync(child.StandardInput.BaseStream, requests.Reader);
        try
        {
            await using CancellationTokenRegistration drain = stopping.Register(() => requests.Writer.TryWrite("shutdown"));
            await foreach (string read in LinesAsync(output).ConfigureAwait(false))
            {
                line = read;
                drained = line is "\"shutdown\"";
                if (drained) break;
                switch (JsonSerializer.Deserialize(line, WorkerJson.Default.WorkerEvent))
                {
                    case { Work: { } job }:
                        foreach ((string delivery, (Task running, _)) in deliveries)
                            if (running.IsCompleted) deliveries.Remove(delivery);

                        JobAttempt attempt = new(job, options, requests.Writer, stopping);
                        deliveries[job.Delivery] = (Task.Run(() => attempt.RunAsync(source.Name, handler), CancellationToken.None), attempt);
                        break;
                    case { Recorded: { } answer }:
                        deliveries.GetValueOrDefault(answer.Delivery).Attempt?.Pending(answer.Request)?.TrySetResult(answer);
                        break;
                    case { Refused: { } refusal }:
                        deliveries.GetValueOrDefault(refusal.Delivery).Attempt?.Pending(refusal.Request)?.TrySetException(new EngineException(refusal.Reason));
                        break;
                    case { Cancel: { } cancelled }:
                        deliveries.GetValueOrDefault(cancelled.Delivery).Attempt?.Cancel(cancelled.Reason);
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
            CancellationReason reason = drained ? CancellationReason.Shutdown : CancellationReason.Lost;
            foreach ((_, JobAttempt attempt) in deliveries.Values) attempt.Cancel(reason);
            await Task.WhenAll(deliveries.Values.Select(static entry => entry.Handler)).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
            requests.Writer.TryComplete();
            await sending.ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
            await output.CompleteAsync().ConfigureAwait(false);
            ended = await EndAsync(child).ConfigureAwait(false);
        }

        await sending.ConfigureAwait(false);
        if (drained && ended.ExitCode is 0) return;
        if (unreadable is not null) throw new EngineException($"The worker of {source.Name} wrote a line this package cannot read: {line}", unreadable);
        string end = ended.Signal is { } signal ? $"was ended by {signal}" : $"ended with status {ended.ExitCode}";
        throw new EngineException($"The worker of {source.Name} {end}. The engine writes its own failures to standard error");
    }

    private static async IAsyncEnumerable<string> LinesAsync(PipeReader reader)
    {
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
                await JsonSerializer.SerializeAsyncEnumerable(input, requests.ReadAllAsync(CancellationToken.None), WorkerJson.Default.JsonNode, topLevelValues: true, CancellationToken.None).ConfigureAwait(false);
            }
            catch (IOException)
            {
            }
        }
    }
}
