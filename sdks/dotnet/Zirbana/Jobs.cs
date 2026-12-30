using System.Collections.ObjectModel;
using System.Data.Common;
using System.Diagnostics;
using System.Diagnostics.CodeAnalysis;
using System.Runtime.CompilerServices;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONNECTIONS]

public interface IJobSender<in TMessage> : IJobQueue
{
    string? Message { get; }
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

public sealed record StreamConnection<TMessage>(StreamConnection Connection, [StringSyntax(StringSyntaxAttribute.Json)] string? Message = null) : IJobSender<TMessage>, IStreamSubscriber<TMessage>
{
    public string Store => Connection.Store;

    public string Name => Connection.Name;

    public string App => Connection.App;

    public Secret Url => Connection.Url;

    public Secret PoolUrl => Connection.PoolUrl;

    public Secret ConnectionString => Connection.ConnectionString;

    public Secret PoolConnectionString => Connection.PoolConnectionString;
}

// --- [OPTIONS]

public sealed record SendOptions
{
    public string? Key { get; init; }

    public TimeSpan? KeyRetention { get; init; }

    public TimeSpan? Delay { get; init; }

    public TimeSpan? Deadline { get; init; }

    public IReadOnlyDictionary<string, string> Headers { get; init; } = ReadOnlyDictionary<string, string>.Empty;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SENDING]

public static class Jobs
{
    extension(IJobSender queue)
    {
        public Task<string> SendAsync<T>(DbConnection connection, T payload, SendOptions? options = null, JsonSerializerOptions? json = null, CancellationToken cancellationToken = default) =>
            EnqueueAsync(queue, connection, Payloads.Write(payload, json).GetRawText(), options ?? new(), cancellationToken);
    }

    extension<TMessage>(IJobSender<TMessage> queue)
    {
        public Task<string> SendAsync(DbConnection connection, TMessage payload, SendOptions? options = null, JsonSerializerOptions? json = null, CancellationToken cancellationToken = default)
        {
            string written = Payloads.Write(payload, json).GetRawText();
            string? refusal = queue.Message is { } message ? MessageSchema.Mismatch(message, written) : null;
            return refusal is null ? EnqueueAsync(queue, connection, written, options ?? new(), cancellationToken) : throw new ArgumentException($"Cannot send to {queue.Name}: {refusal}", nameof(payload));
        }
    }

    extension(IJobQueue queue)
    {
        internal string Stored => queue.Store is "postgres" ? queue.Name : throw new NotSupportedException($"{queue.Name} is stored in {queue.Store}, and this package reaches queues and streams of PostgreSQL alone");

        public Task<int> SignalAsync(DbConnection connection, string name, CancellationToken cancellationToken = default) =>
            ResumeAsync(queue, connection, name, "null", cancellationToken);

        public Task<int> SignalAsync<T>(DbConnection connection, string name, T payload, JsonSerializerOptions? json = null, CancellationToken cancellationToken = default) =>
            ResumeAsync(queue, connection, name, Payloads.Write(payload, json).GetRawText(), cancellationToken);
    }

    private static Task<string> EnqueueAsync(IJobQueue queue, DbConnection connection, string payload, SendOptions options, CancellationToken cancellationToken)
    {
        JsonObject headers = new(options.Headers.Select(static header => KeyValuePair.Create(header.Key, (JsonNode?)header.Value)));
        DistributedContextPropagator.Current.Inject(Activity.Current, headers, static (carrier, name, value) => ((JsonObject)carrier!).TryAdd(name, value));
        return ScalarQuery.SelectAsync<string>(
            connection, null, "SELECT jobs.send($1, $2::json, $3, $4::interval, $5::jsonb, $6::interval, $7::interval)::text",
            [queue.Stored, payload, options.Key, options.Delay, headers.ToJsonString(), options.KeyRetention, options.Deadline], cancellationToken);
    }

    private static Task<int> ResumeAsync(IJobQueue queue, DbConnection connection, string name, string payload, CancellationToken cancellationToken) =>
        ScalarQuery.SelectAsync<int>(connection, null, "SELECT jobs.signal($1, $2, $3::json)", [queue.Stored, name, payload], cancellationToken);
}

// --- [PAYLOADS]

[UnconditionalSuppressMessage("Trimming", "IL2026", Justification = "A trimmed app reads types from the resolver of its options alone, and any other type is refused by name")]
[UnconditionalSuppressMessage("AOT", "IL3050", Justification = "An app compiled ahead of time reads types from the resolver of its options alone, and any other type is refused by name")]
internal static class Payloads
{
    internal const int MaxDepth = 127;

    private static readonly ConditionalWeakTable<JsonSerializerOptions, JsonSerializerOptions> Deepened = [];

    internal static JsonSerializerOptions Deepen(JsonSerializerOptions? json) => json is { MaxDepth: > 0 }
        ? json
        : Deepened.GetValue(json ?? JsonSerializerOptions.Default, static stated => new(stated) { MaxDepth = MaxDepth });

    internal static JsonElement Write<T>(T value, JsonSerializerOptions? json) => value is JsonElement element ? element : JsonSerializer.SerializeToElement(value, Deepen(json));

    internal static T Read<T>(JsonElement element, JsonSerializerOptions? json) => element is T value ? value : element.Deserialize<T>(Deepen(json))!;
}
