using System.Buffers;
using System.Diagnostics;
using System.Globalization;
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

public abstract record WorkerOptions
{
    public ushort Slots { get; init; } = 1;

    public TimeSpan? Timeout { get; init; }

    public TimeSpan? GracePeriod { get; init; }

    public RetryPolicy? Retry { get; init; }

    public string? Version { get; init; }

    public JsonSerializerOptions? Json { get; init; }

    public Action<Job<JsonElement>, Exception> Failed { get; init; } = static (job, error) => Console.Error.WriteLine($"Job {job} failed: {error}");

    private protected virtual IReadOnlyList<Schedule>? Scheduled => null;

    internal Protocol.Initialize Open(Protocol.Source source, string? message, Protocol.WorkerOrigin? origin, string? replica) => new()
    {
        Protocol = Protocol.Spoken,
        Source = source,
        Slots = Slots,
        Worker = new()
        {
            Message = message is null ? null : JsonElement.Parse(message),
            Timeout = Timeout,
            GracePeriod = GracePeriod,
            Retry = Retry,
            Version = Version,
            Origin = origin,
            Replica = replica,
            Schedules = Scheduled,
        },
    };
}

public sealed record WorkOptions : WorkerOptions
{
    public IReadOnlyList<Schedule> Schedules { get; init; } = [];

    private protected override IReadOnlyList<Schedule>? Scheduled => Schedules is [] ? null : Schedules;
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

// --- [ENCODING]

internal sealed class MicrosecondsConverter : JsonConverter<TimeSpan>
{
    public override TimeSpan Read(ref Utf8JsonReader reader, Type typeToConvert, JsonSerializerOptions options) => throw new NotSupportedException();

    public override void Write(Utf8JsonWriter writer, TimeSpan value, JsonSerializerOptions options) =>
        writer.WriteStringValue(string.Create(CultureInfo.InvariantCulture, $"{value.Ticks / TimeSpan.TicksPerMicrosecond}us"));
}

// --- [OPERATIONS] ----------------------------------------------------------------------

public sealed partial class Engine
{
    private Protocol.WorkerOrigin? Origin => (Variable("ZIRBANA_PROCESS"), Variable("ZIRBANA_RELEASE")) is ({ } process, { } release) ? new() { Process = process, Release = release } : null;

    // --- [QUEUES]

    public Task WorkAsync<TMessage>(IJobReceiver<TMessage> queue, Func<Job<TMessage>, CancellationToken, Task> handler, WorkOptions? options = null, CancellationToken stopping = default) =>
        WorkAsync(queue, CompleteAfter(handler), options, stopping);

    public Task WorkAsync<TMessage>(IJobReceiver<TMessage> queue, Func<Job<TMessage>, CancellationToken, IAsyncEnumerable<JobCommand>> handler, WorkOptions? options = null, CancellationToken stopping = default) =>
        WorkAsync(queue, Follow(handler), options, stopping);

    public Task WorkAsync<TMessage>(IJobReceiver<TMessage> queue, Func<Job<TMessage>, CancellationToken, Task<Outcome>> handler, WorkOptions? options = null, CancellationToken stopping = default) =>
        ServeAsync(queue, null, handler, options ?? new(), stopping);

    // --- [STREAMS]

    public Task SubscribeAsync<TMessage>(IStreamSubscriber<TMessage> stream, string name, Func<Job<TMessage>, CancellationToken, Task> handler, SubscribeOptions? options = null, CancellationToken stopping = default) =>
        SubscribeAsync(stream, name, CompleteAfter(handler), options, stopping);

    public Task SubscribeAsync<TMessage>(
        IStreamSubscriber<TMessage> stream, string name, Func<Job<TMessage>, CancellationToken, IAsyncEnumerable<JobCommand>> handler, SubscribeOptions? options = null, CancellationToken stopping = default) =>
        SubscribeAsync(stream, name, Follow(handler), options, stopping);

    public Task SubscribeAsync<TMessage>(
        IStreamSubscriber<TMessage> stream, string name, Func<Job<TMessage>, CancellationToken, Task<Outcome>> handler, SubscribeOptions? options = null, CancellationToken stopping = default)
    {
        SubscribeOptions stated = options ?? new();
        Protocol.InitialPosition from = stated.From switch
        {
            { Position: { } position } => new Protocol.InitialPositionAt { At = (ulong)position },
            { IsEnd: true } => Protocol.InitialPositionName.End,
            _ => Protocol.InitialPositionName.Start,
        };
        return ServeAsync(stream, new() { Name = $"{stream.App}/{name}", From = from }, handler, stated, stopping);
    }

    // --- [HANDLERS]

    private static Func<Job<TMessage>, CancellationToken, Task<Outcome>> CompleteAfter<TMessage>(Func<Job<TMessage>, CancellationToken, Task> handler) => async (job, cancelled) =>
    {
        await handler(job, cancelled).ConfigureAwait(false);
        return Outcome.Completed;
    };

    private static Func<Job<TMessage>, CancellationToken, Task<Outcome>> Follow<TMessage>(Func<Job<TMessage>, CancellationToken, IAsyncEnumerable<JobCommand>> handler) =>
        (job, cancelled) => job.FollowAsync(handler(job, cancelled));

    // --- [SESSIONS]

    private async Task ServeAsync<TMessage>(
        IJobSource<TMessage> queue, Protocol.Group? group, Func<Job<TMessage>, CancellationToken, Task<Outcome>> handler, WorkerOptions options, CancellationToken stopping)
    {
        if (stopping.IsCancellationRequested) return;
        Protocol.Source source = new() { Url = (string)queue.Url, PoolUrl = (string)queue.PoolUrl, Name = queue.Stored, Group = group };
        byte[] opening = [.. JsonSerializer.SerializeToUtf8Bytes(options.Open(source, queue.Message, Origin, Variable("ZIRBANA_REPLICA")), Protocol.Json.Default.Initialize), (byte)'\n'];
        JsonSerializerOptions json = new(Payloads.Deepen(options.Json)) { AllowOutOfOrderMetadataProperties = true };
        Channel<Protocol.Request> requests = Channel.CreateUnbounded<Protocol.Request>();
        Dictionary<string, (Task Handling, JobAttempt Attempt)> deliveries = new(StringComparer.Ordinal);
        Process child = Attach("work");
        PipeReader output = PipeReader.Create(child.StandardOutput.BaseStream, new(leaveOpen: true));
        Task sending = SendAsync(child.StandardInput.BaseStream, opening, requests.Reader, Protocol.Json.Default.Request);
        SessionEnd end;
        await using (stopping.Register(() => requests.Writer.TryWrite(Protocol.RequestShutdown.Shutdown)))
            end = await ReadAsync(output, React).ConfigureAwait(false);

        if (end is SessionEnd.Unreadable) child.Signal(PosixSignal.SIGTERM);
        foreach ((_, JobAttempt attempt) in deliveries.Values) attempt.Revoke(CancellationReason.Lost);
        await Task.WhenAll(deliveries.Values.Select(static delivery => delivery.Handling)).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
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

        void React(Protocol.Response received)
        {
            switch (received)
            {
                case Protocol.ResponseWork { Work: var delivered }:
                    foreach ((string delivery, (Task handling, _)) in deliveries)
                        if (handling.IsCompleted) deliveries.Remove(delivery);

                    JobAttempt attempt = new(delivered, json, requests.Writer);
                    deliveries[delivered.Delivery] = (Task.Run(() => attempt.RunAsync(source.Name, handler, options.Failed, stopping), CancellationToken.None), attempt);
                    break;
                case Protocol.ResponseAnswer { Answer: var answered }:
                    Find(answered.Delivery)?.Answer(answered.Request, answered.Value);
                    break;
                case Protocol.ResponseRefused { Refused: var refused }:
                    Find(refused.Delivery)?.Refuse(refused.Request, refused.Reason);
                    break;
                case Protocol.ResponseCancel { Cancel: var cancelled }:
                    Find(cancelled.Delivery)?.Cancel(cancelled.Reason);
                    break;
                case Protocol.ResponseRevoke { Revoke: var revoked }:
                    Find(revoked.Delivery)?.Revoke(revoked.Reason);
                    break;
                default:
                    throw new JsonException("The line holds no response of the worker protocol");
            }
        }

        JobAttempt? Find(string delivery) => deliveries.GetValueOrDefault(delivery).Attempt;
    }

    private string? Variable(string name) => (Environment.GetValueOrDefault(name) ?? System.Environment.GetEnvironmentVariable(name)) is { Length: > 0 } value ? value : null;

    private static async Task<SessionEnd> ReadAsync(PipeReader output, Action<Protocol.Response> react)
    {
        string line = "";
        try
        {
            await foreach (string read in LinesAsync(output).ConfigureAwait(false))
            {
                line = read;
                Protocol.Response received = JsonSerializer.Deserialize(line, Protocol.Json.Default.Response);
                if (received is Protocol.ResponseShutdown) return new SessionEnd.Acknowledged();
                react(received);
            }

            return new SessionEnd.Lost();
        }
        catch (JsonException cause)
        {
            return new SessionEnd.Unreadable(line, cause);
        }
    }

    // --- [LINES]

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

    private static async Task SendAsync<TRequest>(Stream input, ReadOnlyMemory<byte> opening, ChannelReader<TRequest> requests, JsonTypeInfo<TRequest> contract)
    {
        using (input)
        {
            try
            {
                await input.WriteAsync(opening, CancellationToken.None).ConfigureAwait(false);
                await input.FlushAsync(CancellationToken.None).ConfigureAwait(false);
                await JsonSerializer.SerializeAsyncEnumerable(input, requests.ReadAllAsync(CancellationToken.None), contract, topLevelValues: true, CancellationToken.None).ConfigureAwait(false);
            }
            catch (IOException)
            {
            }
        }
    }
}
