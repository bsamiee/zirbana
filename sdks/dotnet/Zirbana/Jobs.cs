using System.Collections.ObjectModel;
using System.Data.Common;
using System.Diagnostics;
using System.Diagnostics.CodeAnalysis;
using System.Runtime.CompilerServices;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Text.Json.Serialization.Metadata;

namespace Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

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
        [OverloadResolutionPriority(1)]
        [RequiresDynamicCode("Pass a JsonTypeInfo to send from an app compiled ahead of time")]
        [RequiresUnreferencedCode("Pass a JsonTypeInfo to send from a trimmed app")]
        public Task<string> SendAsync<T>(DbConnection connection, T payload, SendOptions? options = null, JsonSerializerOptions? json = null, CancellationToken cancellationToken = default)
        {
            JsonSerializerOptions stated = json ?? JsonSerializerOptions.Default;
            stated.MakeReadOnly(populateMissingResolver: true);
            return queue.SendAsync(connection, payload, (JsonTypeInfo<T>)stated.GetTypeInfo(typeof(T)), options, cancellationToken);
        }

        public async Task<string> SendAsync<T>(DbConnection connection, T payload, JsonTypeInfo<T> type, SendOptions? options = null, CancellationToken cancellationToken = default)
        {
            if (queue.Store is not "postgres") throw new NotSupportedException($"{queue.Name} is on {queue.Store}, which takes no job in a transaction");
            JsonObject headers = new((options?.Headers ?? ReadOnlyDictionary<string, string>.Empty).Select(static header => KeyValuePair.Create(header.Key, (JsonNode?)header.Value)));
            DistributedContextPropagator.Current.Inject(Activity.Current, headers, static (carrier, name, value) => ((JsonObject)carrier!).TryAdd(name, value));
            await using DbCommand command = connection.CreateCommand();
            command.CommandText = "SELECT jobs.send($1, $2::json, $3, $4::interval, $5::jsonb)::text";
            foreach (object? value in (IEnumerable<object?>)[queue.Name, JsonSerializer.Serialize(payload, type), options?.Key, options?.Delay, headers.ToJsonString()])
            {
                DbParameter parameter = command.CreateParameter();
                parameter.Value = value ?? DBNull.Value;
                command.Parameters.Add(parameter);
            }

            return (string)(await command.ExecuteScalarAsync(cancellationToken).ConfigureAwait(false))!;
        }
    }
}
