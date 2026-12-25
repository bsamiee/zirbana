using System.Collections.ObjectModel;
using System.Data.Common;
using System.Diagnostics;
using System.Diagnostics.CodeAnalysis;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONNECTIONS]

public interface IJobSender<TMessage> : IJobQueue;

public interface IJobReceiver<TMessage> : IJobReceiver;

public sealed record QueueConnection<TMessage>(QueueConnection Connection) : IJobSender<TMessage>, IJobReceiver<TMessage>
{
    public string Store => Connection.Store;

    public string Name => Connection.Name;

    public Secret Url => Connection.Url;

    public Secret PoolUrl => Connection.PoolUrl;

    public static QueueConnection<TMessage> Read(Variables variables, string name) => new(QueueConnection.Read(variables, name));
}

public sealed record QueueSenderConnection<TMessage>(QueueSenderConnection Connection) : IJobSender<TMessage>
{
    public string Store => Connection.Store;

    public string Name => Connection.Name;

    public static QueueSenderConnection<TMessage> Read(Variables variables, string name) => new(QueueSenderConnection.Read(variables, name));
}

public sealed record QueueReceiverConnection<TMessage>(QueueReceiverConnection Connection) : IJobReceiver<TMessage>
{
    public string Store => Connection.Store;

    public string Name => Connection.Name;

    public Secret Url => Connection.Url;

    public Secret PoolUrl => Connection.PoolUrl;

    public static QueueReceiverConnection<TMessage> Read(Variables variables, string name) => new(QueueReceiverConnection.Read(variables, name));
}

public sealed record StreamConnection<TMessage>(StreamConnection Connection) : IJobSender<TMessage>
{
    public string Store => Connection.Store;

    public string Name => Connection.Name;

    public static StreamConnection<TMessage> Read(Variables variables, string name) => new(StreamConnection.Read(variables, name));
}

// --- [OPTIONS]

public sealed record SendOptions
{
    public string? Key { get; init; }

    public TimeSpan? Delay { get; init; }

    public IReadOnlyDictionary<string, string> Headers { get; init; } = ReadOnlyDictionary<string, string>.Empty;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

public static class Jobs
{
    extension(IJobSender queue)
    {
        public Task<string> SendAsync<T>(DbConnection connection, T payload, SendOptions? options = null, JsonSerializerOptions? json = null, CancellationToken cancellationToken = default) =>
            EnqueueAsync(queue, connection, Text(payload, json), options, cancellationToken);
    }

    extension<TMessage>(IJobSender<TMessage> queue)
    {
        public Task<string> SendAsync(DbConnection connection, TMessage payload, SendOptions? options = null, JsonSerializerOptions? json = null, CancellationToken cancellationToken = default) =>
            EnqueueAsync(queue, connection, Text(payload, json), options, cancellationToken);
    }

    extension(IJobQueue queue)
    {
        public Task<int> SignalAsync(DbConnection connection, string name, CancellationToken cancellationToken = default) =>
            ResumeAsync(queue, connection, name, "null", cancellationToken);

        public Task<int> SignalAsync<T>(DbConnection connection, string name, T payload, JsonSerializerOptions? json = null, CancellationToken cancellationToken = default) =>
            ResumeAsync(queue, connection, name, Text(payload, json), cancellationToken);
    }

    private static async Task<string> EnqueueAsync(IJobQueue queue, DbConnection connection, string payload, SendOptions? options, CancellationToken cancellationToken)
    {
        JsonObject headers = new((options?.Headers ?? ReadOnlyDictionary<string, string>.Empty).Select(static header => KeyValuePair.Create(header.Key, (JsonNode?)header.Value)));
        DistributedContextPropagator.Current.Inject(Activity.Current, headers, static (carrier, name, value) => ((JsonObject)carrier!).TryAdd(name, value));
        return (string)await SelectAsync(
            queue, connection, "SELECT jobs.send($1, $2::json, $3, $4::interval, $5::jsonb)::text", [queue.Name, payload, options?.Key, options?.Delay, headers.ToJsonString()], cancellationToken).ConfigureAwait(false);
    }

    private static async Task<int> ResumeAsync(IJobQueue queue, DbConnection connection, string name, string payload, CancellationToken cancellationToken) =>
        (int)await SelectAsync(queue, connection, "SELECT jobs.signal($1, $2, $3::json)", [queue.Name, name, payload], cancellationToken).ConfigureAwait(false);

    private static async Task<object> SelectAsync(IJobQueue queue, DbConnection connection, string call, IEnumerable<object?> values, CancellationToken cancellationToken)
    {
        if (queue.Store is not "postgres") throw new NotSupportedException($"{queue.Name} is on {queue.Store}, which joins no transaction");
        await using DbCommand command = connection.CreateCommand();
        command.CommandText = call;
        foreach (object? value in values)
        {
            DbParameter parameter = command.CreateParameter();
            parameter.Value = value ?? DBNull.Value;
            command.Parameters.Add(parameter);
        }

        return (await command.ExecuteScalarAsync(cancellationToken).ConfigureAwait(false))!;
    }

    [UnconditionalSuppressMessage("Trimming", "IL2026", Justification = "A trimmed app reads types from the resolver of its options alone, and any other type is refused by name")]
    [UnconditionalSuppressMessage("AOT", "IL3050", Justification = "An app compiled ahead of time reads types from the resolver of its options alone, and any other type is refused by name")]
    private static string Text<T>(T payload, JsonSerializerOptions? json) => JsonSerializer.Serialize(payload, json);
}
