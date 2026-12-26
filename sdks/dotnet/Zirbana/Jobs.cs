using System.Collections.ObjectModel;
using System.Data.Common;
using System.Diagnostics;
using System.Diagnostics.CodeAnalysis;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

public sealed record MessageConnection<TConnection, TMessage>(TConnection Connection) : IJobQueue
    where TConnection : IJobQueue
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

    extension<TConnection, TMessage>(MessageConnection<TConnection, TMessage> queue)
        where TConnection : IJobSender
    {
        public Task<string> SendAsync(DbConnection connection, TMessage payload, SendOptions? options = null, JsonSerializerOptions? json = null, CancellationToken cancellationToken = default) =>
            queue.Connection.SendAsync(connection, payload, options, json, cancellationToken);
    }

    extension(IJobQueue queue)
    {
        public Task<int> SignalAsync(DbConnection connection, string name, CancellationToken cancellationToken = default) =>
            ResumeAsync(queue, connection, name, "null", cancellationToken);

        public Task<int> SignalAsync<T>(DbConnection connection, string name, T payload, JsonSerializerOptions? json = null, CancellationToken cancellationToken = default) =>
            ResumeAsync(queue, connection, name, Serialize(payload, json), cancellationToken);
    }

    private static Task<string> EnqueueAsync(IJobSender queue, DbConnection connection, string payload, SendOptions? options, CancellationToken cancellationToken)
    {
        JsonObject headers = new((options?.Headers ?? ReadOnlyDictionary<string, string>.Empty).Select(static header => KeyValuePair.Create(header.Key, (JsonNode?)header.Value)));
        DistributedContextPropagator.Current.Inject(Activity.Current, headers, static (carrier, name, value) => ((JsonObject)carrier!).TryAdd(name, value));
        return SelectAsync<string>(
            connection, null, "SELECT jobs.send($1, $2::json, $3, $4::interval, $5::jsonb, $6::interval)::text", [QueueName(queue), payload, options?.Key, options?.Delay, headers.ToJsonString(), options?.KeyRetention], cancellationToken);
    }

    private static Task<int> ResumeAsync(IJobQueue queue, DbConnection connection, string name, string payload, CancellationToken cancellationToken) =>
        SelectAsync<int>(connection, null, "SELECT jobs.signal($1, $2, $3::json)", [QueueName(queue), name, payload], cancellationToken);

    private static string QueueName(IJobQueue queue) => queue.Store is "postgres" ? queue.Name : throw new NotSupportedException($"{queue.Name} is on {queue.Store}, which joins no transaction");

    internal static async Task<TResult> SelectAsync<TResult>(DbConnection connection, DbTransaction? transaction, string sql, IEnumerable<object?> values, CancellationToken cancellationToken)
    {
        await using DbCommand command = connection.CreateCommand();
        if (transaction is not null) command.Transaction = transaction;
        command.CommandText = sql;
        foreach (object? value in values)
        {
            DbParameter parameter = command.CreateParameter();
            parameter.Value = value ?? DBNull.Value;
            command.Parameters.Add(parameter);
        }

        return (TResult)(await command.ExecuteScalarAsync(cancellationToken).ConfigureAwait(false))!;
    }

    [UnconditionalSuppressMessage("Trimming", "IL2026", Justification = "A trimmed app reads types from the resolver of its options alone, and any other type is refused by name")]
    [UnconditionalSuppressMessage("AOT", "IL3050", Justification = "An app compiled ahead of time reads types from the resolver of its options alone, and any other type is refused by name")]
    private static string Serialize<T>(T payload, JsonSerializerOptions? json) => JsonSerializer.Serialize(payload, json);
}
