using System.Buffers;
using System.Diagnostics;
using System.IO.Pipelines;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;
using System.Text.Json.Serialization.Metadata;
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

    private protected virtual IReadOnlyList<Schedule>? Scheduled => null;

    internal WorkerOpening Open(WorkerSource source, string? message) =>
        new(Protocol.Spoken, source, Slots, new(message is null ? null : JsonElement.Parse(message), Timeout, GracePeriod, Retry, Version, Scheduled));
}

[JsonConverter(typeof(JsonStringEnumConverter<MissedTimes>))]
public enum MissedTimes
{
    [JsonStringEnumMemberName("newest")]
    Newest,
    [JsonStringEnumMemberName("all")]
    All,
    [JsonStringEnumMemberName("skip")]
    Skip,
}

public sealed record Schedule(string Cron, string? Name = null, MissedTimes Missed = MissedTimes.Newest);

public sealed record WorkOptions : WorkerOptions
{
    public IReadOnlyList<Schedule> Schedules { get; init; } = [];

    private protected override IReadOnlyList<Schedule>? Scheduled => Schedules is [] ? null : Schedules;
}

public readonly record struct InitialPosition
{
    private readonly GroupPosition? _position;

    private InitialPosition(GroupPosition position) => _position = position;

    public static InitialPosition Start => default;

    public static InitialPosition End { get; } = new(PositionWord.End);

    internal GroupPosition Position => _position ?? PositionWord.Start;

    public static InitialPosition At(long position)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(position);
        return new(new PositionOffset(position));
    }
}

public sealed record SubscribeOptions : WorkerOptions
{
    public InitialPosition From { get; init; }
}

// --- [SESSIONS]

internal closed record SessionEnd
{
    internal sealed record Acknowledged : SessionEnd;

    internal sealed record Lost : SessionEnd;

    internal sealed record Unreadable(string Line, JsonException Cause) : SessionEnd;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

public sealed partial class Engine
{
    public Task WorkAsync(IJobReceiver queue, Func<Job<JsonElement>, CancellationToken, Task> handler, WorkOptions? options = null, CancellationToken stopping = default) =>
        WorkAsync(queue, CompleteAfter(handler), options, stopping);

    public Task WorkAsync(IJobReceiver queue, Func<Job<JsonElement>, CancellationToken, Task<Outcome>> handler, WorkOptions? options = null, CancellationToken stopping = default) =>
        ServeAsync((queue.Store, queue.Name, queue.Url, queue.PoolUrl, null), null, handler, options ?? new(), stopping);

    public Task WorkAsync<TMessage>(IJobReceiver<TMessage> queue, Func<Job<TMessage>, CancellationToken, Task> handler, WorkOptions? options = null, CancellationToken stopping = default) =>
        WorkAsync(queue, CompleteAfter(handler), options, stopping);

    public Task WorkAsync<TMessage>(IJobReceiver<TMessage> queue, Func<Job<TMessage>, CancellationToken, Task<Outcome>> handler, WorkOptions? options = null, CancellationToken stopping = default) =>
        ServeAsync((queue.Store, queue.Name, queue.Url, queue.PoolUrl, queue.Message), null, handler, options ?? new(), stopping);

    public Task SubscribeAsync(StreamConnection stream, string name, Func<Job<JsonElement>, CancellationToken, Task> handler, SubscribeOptions? options = null, CancellationToken stopping = default) =>
        SubscribeAsync<JsonElement>(new(stream), name, CompleteAfter(handler), options, stopping);

    public Task SubscribeAsync(StreamConnection stream, string name, Func<Job<JsonElement>, CancellationToken, Task<Outcome>> handler, SubscribeOptions? options = null, CancellationToken stopping = default) =>
        SubscribeAsync<JsonElement>(new(stream), name, handler, options, stopping);

    public Task SubscribeAsync<TMessage>(StreamConnection<TMessage> stream, string name, Func<Job<TMessage>, CancellationToken, Task> handler, SubscribeOptions? options = null, CancellationToken stopping = default) =>
        SubscribeAsync(stream, name, CompleteAfter(handler), options, stopping);

    public Task SubscribeAsync<TMessage>(
        StreamConnection<TMessage> stream, string name, Func<Job<TMessage>, CancellationToken, Task<Outcome>> handler, SubscribeOptions? options = null, CancellationToken stopping = default)
    {
        (StreamConnection source, SubscribeOptions stated) = (stream.Connection, options ?? new());
        return ServeAsync((source.Store, source.Name, source.Url, source.PoolUrl, stream.Message), new($"{source.App}/{name}", stated.From.Position), handler, stated, stopping);
    }

    private static Func<Job<TMessage>, CancellationToken, Task<Outcome>> CompleteAfter<TMessage>(Func<Job<TMessage>, CancellationToken, Task> handler) => async (job, cancelled) =>
    {
        await handler(job, cancelled).ConfigureAwait(false);
        return Outcome.Completed;
    };

    private async Task ServeAsync<TMessage>(
        (string Store, string Name, Secret Url, Secret PoolUrl, string? Message) source, ConsumerGroup? group, Func<Job<TMessage>, CancellationToken, Task<Outcome>> handler, WorkerOptions options, CancellationToken stopping)
    {
        if (stopping.IsCancellationRequested) return;
        if (source.Store is not "postgres") throw new NotSupportedException($"{source.Name} is on {source.Store}, which has no worker");
        Payloads payloads = new(options.Json);
        Channel<WorkerRequest> requests = Channel.CreateUnbounded<WorkerRequest>();
        requests.Writer.TryWrite(options.Open(new((string)source.Url, (string)source.PoolUrl, source.Name, group), source.Message));
        Dictionary<string, (Task Handler, JobAttempt Attempt)> deliveries = new(StringComparer.Ordinal);
        Process child = Attach("work");
        PipeReader output = PipeReader.Create(child.StandardOutput.BaseStream, new(leaveOpen: true));
        Task sending = SendAsync(child.StandardInput.BaseStream, requests.Reader, WorkerJson.Default.WorkerRequest);
        SessionEnd end;
        await using (stopping.Register(() => requests.Writer.TryWrite(WorkerSignal.Shutdown)))
            end = await ReadAsync(output, React).ConfigureAwait(false);

        if (end is SessionEnd.Unreadable) child.Signal(PosixSignal.SIGTERM);
        foreach ((_, JobAttempt attempt) in deliveries.Values) attempt.Revoke();
        await Task.WhenAll(deliveries.Values.Select(static entry => entry.Handler)).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
        requests.Writer.TryComplete();
        await sending.ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
        await output.CompleteAsync().ConfigureAwait(false);
        ProcessExitStatus status = await EndAsync(child).ConfigureAwait(false);
        await sending.ConfigureAwait(false);
        if (end is SessionEnd.Acknowledged && status.ExitCode is 0) return;
        throw end switch
        {
            SessionEnd.Unreadable(var line, var cause) => new EngineException($"The worker of {source.Name} wrote a line this package cannot read: {line}", cause),
            SessionEnd.Acknowledged or SessionEnd.Lost when status.Signal is { } signal => new EngineException($"The worker of {source.Name} was ended by {signal}. The engine writes its own failures to standard error"),
            SessionEnd.Acknowledged or SessionEnd.Lost => new EngineException($"The worker of {source.Name} ended with status {status.ExitCode}. The engine writes its own failures to standard error"),
        };

        void React(WorkerEvent received)
        {
            switch (received)
            {
                case WorkEvent { Work: var delivered }:
                    foreach ((string delivery, (Task running, _)) in deliveries)
                        if (running.IsCompleted) deliveries.Remove(delivery);

                    JobAttempt attempt = new(delivered, payloads, requests.Writer);
                    deliveries[delivered.Token] = (Task.Run(() => attempt.RunAsync(source.Name, handler, options.Failed, stopping), CancellationToken.None), attempt);
                    break;
                case AnswerEvent { Answer: var reply }:
                    deliveries.GetValueOrDefault(reply.Delivery).Attempt?.Pending(reply.Request)?.TrySetResult(reply.Value);
                    break;
                case RefusedEvent { Refused: var refusal }:
                    deliveries.GetValueOrDefault(refusal.Delivery).Attempt?.Pending(refusal.Request)?.TrySetException(new EngineException(refusal.Reason));
                    break;
                case CancelEvent { Cancel: var cancelled }:
                    deliveries.GetValueOrDefault(cancelled.Delivery).Attempt?.Cancel();
                    break;
                case RevokeEvent { Revoke: var revoked }:
                    deliveries.GetValueOrDefault(revoked.Delivery).Attempt?.Revoke();
                    break;
                default:
                    throw new JsonException("The line holds no event of the worker protocol");
            }
        }
    }

    private static async Task<SessionEnd> ReadAsync(PipeReader output, Action<WorkerEvent> react)
    {
        string line = "";
        try
        {
            await foreach (string read in LinesAsync(output).ConfigureAwait(false))
            {
                line = read;
                WorkerEvent received = JsonSerializer.Deserialize(line, WorkerJson.Default.WorkerEvent);
                if (received is WorkerSignal) return new SessionEnd.Acknowledged();
                react(received);
            }

            return new SessionEnd.Lost();
        }
        catch (JsonException cause)
        {
            return new SessionEnd.Unreadable(line, cause);
        }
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

    private static async Task SendAsync<TRequest>(Stream input, ChannelReader<TRequest> requests, JsonTypeInfo<TRequest> contract)
    {
        using (input)
        {
            try
            {
                await JsonSerializer.SerializeAsyncEnumerable(input, requests.ReadAllAsync(CancellationToken.None), contract, topLevelValues: true, CancellationToken.None).ConfigureAwait(false);
            }
            catch (IOException)
            {
            }
        }
    }
}
