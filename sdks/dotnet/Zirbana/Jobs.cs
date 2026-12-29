using System.Collections.ObjectModel;
using System.Data.Common;
using System.Diagnostics;
using System.Diagnostics.CodeAnalysis;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

public interface IJobSender<in TMessage> : IJobQueue
{
    string? Message { get; }
}

public interface IJobReceiver<out TMessage> : IJobQueue
{
    string? Message { get; }

    Secret Url { get; }

    Secret PoolUrl { get; }
}

public sealed record QueueConnection<TMessage>(QueueConnection Connection, [StringSyntax(StringSyntaxAttribute.Json)] string? Message = null) : IJobSender<TMessage>, IJobReceiver<TMessage>
{
    public string Store => Connection.Store;

    public string Name => Connection.Name;

    public Secret Url => Connection.Url;

    public Secret PoolUrl => Connection.PoolUrl;
}

public sealed record QueueSenderConnection<TMessage>(QueueSenderConnection Connection, [StringSyntax(StringSyntaxAttribute.Json)] string? Message = null) : IJobSender<TMessage>
{
    public string Store => Connection.Store;

    public string Name => Connection.Name;
}

public sealed record QueueReceiverConnection<TMessage>(QueueReceiverConnection Connection, [StringSyntax(StringSyntaxAttribute.Json)] string? Message = null) : IJobReceiver<TMessage>
{
    public string Store => Connection.Store;

    public string Name => Connection.Name;

    public Secret Url => Connection.Url;

    public Secret PoolUrl => Connection.PoolUrl;
}

public sealed record StreamConnection<TMessage>(StreamConnection Connection, [StringSyntax(StringSyntaxAttribute.Json)] string? Message = null) : IJobSender<TMessage>
{
    public string Store => Connection.Store;

    public string Name => Connection.Name;
}

public sealed record SendOptions
{
    public string? Key { get; init; }

    public TimeSpan? KeyRetention { get; init; }

    public TimeSpan? Delay { get; init; }

    public IReadOnlyDictionary<string, string> Headers { get; init; } = ReadOnlyDictionary<string, string>.Empty;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

public static class Jobs
{
    extension(IJobSender queue)
    {
        public Task<string> SendAsync<T>(DbConnection connection, T payload, SendOptions? options = null, JsonSerializerOptions? json = null, CancellationToken cancellationToken = default) =>
            EnqueueAsync(queue, connection, Serialize(payload, json), options, cancellationToken);
    }

    extension<TMessage>(IJobSender<TMessage> queue)
    {
        public Task<string> SendAsync(DbConnection connection, TMessage payload, SendOptions? options = null, JsonSerializerOptions? json = null, CancellationToken cancellationToken = default)
        {
            string written = Serialize(payload, json);
            string? refusal = queue.Message is { } message ? MessageSchema.Mismatch(message, written) : null;
            return refusal is null ? EnqueueAsync(queue, connection, written, options, cancellationToken) : throw new JsonException($"Cannot send to {queue.Name}: {refusal}");
        }
    }

    extension(IJobQueue queue)
    {
        public Task<int> SignalAsync(DbConnection connection, string name, CancellationToken cancellationToken = default) =>
            ResumeAsync(queue, connection, name, "null", cancellationToken);

        public Task<int> SignalAsync<T>(DbConnection connection, string name, T payload, JsonSerializerOptions? json = null, CancellationToken cancellationToken = default) =>
            ResumeAsync(queue, connection, name, Serialize(payload, json), cancellationToken);
    }

    private static Task<string> EnqueueAsync(IJobQueue queue, DbConnection connection, string payload, SendOptions? options, CancellationToken cancellationToken)
    {
        JsonObject headers = new((options?.Headers ?? ReadOnlyDictionary<string, string>.Empty).Select(static header => KeyValuePair.Create(header.Key, (JsonNode?)header.Value)));
        DistributedContextPropagator.Current.Inject(Activity.Current, headers, static (carrier, name, value) => ((JsonObject)carrier!).TryAdd(name, value));
        return ScalarQuery.SelectAsync<string>(
            connection, null, "SELECT jobs.send($1, $2::json, $3, $4::interval, $5::jsonb, $6::interval)::text", [QueueName(queue), payload, options?.Key, options?.Delay, headers.ToJsonString(), options?.KeyRetention], cancellationToken);
    }

    private static Task<int> ResumeAsync(IJobQueue queue, DbConnection connection, string name, string payload, CancellationToken cancellationToken) =>
        ScalarQuery.SelectAsync<int>(connection, null, "SELECT jobs.signal($1, $2, $3::json)", [QueueName(queue), name, payload], cancellationToken);

    private static string QueueName(IJobQueue queue) => queue.Store is "postgres" ? queue.Name : throw new NotSupportedException($"{queue.Name} is on {queue.Store}, which joins no transaction");

    [UnconditionalSuppressMessage("Trimming", "IL2026", Justification = "A trimmed app reads types from the resolver of its options alone, and any other type is refused by name")]
    [UnconditionalSuppressMessage("AOT", "IL3050", Justification = "An app compiled ahead of time reads types from the resolver of its options alone, and any other type is refused by name")]
    private static string Serialize<T>(T payload, JsonSerializerOptions? json) => JsonSerializer.Serialize(payload, json);
}
