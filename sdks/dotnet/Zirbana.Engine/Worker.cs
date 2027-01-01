using System.Diagnostics;
using System.Globalization;
using System.Runtime.InteropServices;
using System.Text.Json;
using System.Text.Json.Serialization;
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

    internal Protocol.Initialize Open(Protocol.Source source, string? message, IReadOnlyList<Schedule>? schedules) => new()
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
            Schedules = schedules,
        },
    };
}

public sealed record WorkOptions : WorkerOptions
{
    public IReadOnlyList<Schedule>? Schedules { get; init; }
}

public sealed record SubscribeOptions : WorkerOptions
{
    public InitialPosition From { get; init; }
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

    // --- [QUEUES]

    public Task WorkAsync<TMessage>(IJobReceiver<TMessage> queue, Func<Job<TMessage>, CancellationToken, Task> handler, WorkOptions? options = null, CancellationToken stopping = default) =>
        WorkAsync(queue, CompleteAfter(handler), options, stopping);

    public Task WorkAsync<TMessage>(IJobReceiver<TMessage> queue, Func<Job<TMessage>, CancellationToken, IAsyncEnumerable<JobCommand>> handler, WorkOptions? options = null, CancellationToken stopping = default) =>
        WorkAsync(queue, Follow(handler), options, stopping);

    public Task WorkAsync<TMessage>(IJobReceiver<TMessage> queue, Func<Job<TMessage>, CancellationToken, Task<Outcome>> handler, WorkOptions? options = null, CancellationToken stopping = default) =>
        ServeAsync(queue, null, options?.Schedules, handler, options ?? new(), stopping);

    // --- [STREAMS]

    public Task SubscribeAsync<TMessage>(IStreamSubscriber<TMessage> stream, string name, Func<Job<TMessage>, CancellationToken, Task> handler, SubscribeOptions? options = null, CancellationToken stopping = default) =>
        SubscribeAsync(stream, name, CompleteAfter(handler), options, stopping);

    public Task SubscribeAsync<TMessage>(
        IStreamSubscriber<TMessage> stream, string name, Func<Job<TMessage>, CancellationToken, IAsyncEnumerable<JobCommand>> handler, SubscribeOptions? options = null, CancellationToken stopping = default) =>
        SubscribeAsync(stream, name, Follow(handler), options, stopping);

    public Task SubscribeAsync<TMessage>(
        IStreamSubscriber<TMessage> stream, string name, Func<Job<TMessage>, CancellationToken, Task<Outcome>> handler, SubscribeOptions? options = null, CancellationToken stopping = default) =>
        ServeAsync(stream, new() { Name = $"{stream.App}/{name}", From = options?.From.ToString() }, null, handler, options ?? new(), stopping);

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
        IJobSource<TMessage> queue, Protocol.Group? group, IReadOnlyList<Schedule>? schedules, Func<Job<TMessage>, CancellationToken, Task<Outcome>> handler, WorkerOptions options, CancellationToken stopping)
    {
        if (stopping.IsCancellationRequested) return;
        CancellationTokenSource terminated = new();
        CancellationToken draining = stopping.CanBeCanceled ? stopping : terminated.Token;
        using PosixSignalRegistration? termination = stopping.CanBeCanceled ? null : PosixSignalRegistration.Create(PosixSignal.SIGTERM, Drain);
        using PosixSignalRegistration? interruption = stopping.CanBeCanceled ? null : PosixSignalRegistration.Create(PosixSignal.SIGINT, Drain);
        Protocol.Source source = new() { Url = (string)queue.Url, PoolUrl = (string)queue.PoolUrl, Name = queue.Stored, Group = group };
        string opening = JsonSerializer.Serialize(options.Open(source, queue.Message, schedules), Protocol.Json.Default.Initialize);
        JsonSerializerOptions json = new(Payloads.Deepen(options.Json)) { AllowOutOfOrderMetadataProperties = true };
        Channel<Protocol.Request> requests = Channel.CreateUnbounded<Protocol.Request>();
        Dictionary<string, (Task Handling, JobAttempt Attempt)> deliveries = new(StringComparer.Ordinal);
        Exchange engine = Attach("work");
        Task sending = SendAsync();
        Task<bool> listening = ListenAsync();
        await using (draining.Register(() => requests.Writer.TryWrite(Protocol.RequestShutdown.Shutdown)))
            await ((Task)listening).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);

        foreach ((_, JobAttempt attempt) in deliveries.Values) attempt.Revoke(CancellationReason.Lost);
        await Task.WhenAll(deliveries.Values.Select(static delivery => delivery.Handling)).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
        requests.Writer.TryComplete();
        ProcessExitStatus status = await engine.EndAsync(sending).ConfigureAwait(false);
        await sending.ConfigureAwait(false);
        if (listening.IsCompletedSuccessfully && listening.Result && status.ExitCode is 0) return;
        throw new EngineException($"The worker of {source.Name}", status, listening.Exception?.InnerException);

        void Drain(PosixSignalContext signal)
        {
            signal.Cancel = !terminated.IsCancellationRequested;
            terminated.Cancel();
        }

        async Task SendAsync()
        {
            try
            {
                await engine.WriteAsync(opening).ConfigureAwait(false);
                await foreach (Protocol.Request request in requests.Reader.ReadAllAsync(CancellationToken.None).ConfigureAwait(false))
                    await engine.WriteAsync(JsonSerializer.Serialize(request, Protocol.Json.Default.Request)).ConfigureAwait(false);
            }
            finally
            {
                engine.Close();
            }
        }

        async Task<bool> ListenAsync()
        {
            while (await engine.ReadAsync().ConfigureAwait(false) is { } line)
            {
                switch (engine.Decode(line, Protocol.Json.Default.Response))
                {
                    case Protocol.ResponseShutdown.Shutdown:
                        return true;
                    case Protocol.ResponseWork { Work: var delivered }:
                        Start(delivered);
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
                        throw engine.Refuse(line);
                }
            }

            return false;
        }

        void Start(Protocol.Envelope delivered)
        {
            foreach ((string former, (Task handling, _)) in deliveries)
                if (handling.IsCompleted) deliveries.Remove(former);

            JobAttempt attempt = new(delivered, json, requests.Writer);
            deliveries[delivered.Delivery] = (Task.Run(() => attempt.RunAsync(source.Name, handler, options.Failed, stopping), CancellationToken.None), attempt);
        }

        JobAttempt? Find(string delivery) => deliveries.GetValueOrDefault(delivery).Attempt;
    }
}
