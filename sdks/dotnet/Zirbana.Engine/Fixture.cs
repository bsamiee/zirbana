using System.Diagnostics;
using System.Text.Json.Nodes;

namespace Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

public sealed class Fixture : IAsyncDisposable
{
    private Process? _session;

    internal Fixture(Process session, Resource<RelationalDatabaseConnection> database, JsonObject values)
    {
        _session = session;
        Variables = values.ToDictionary(pair => $"{database.Variable}_{pair.Key}", static pair => pair.Value!.GetValue<string>(), StringComparer.Ordinal);
        Connection = database.Read(Variables.GetValueOrDefault);
    }

    public RelationalDatabaseConnection Connection { get; }

    public IReadOnlyDictionary<string, string> Variables { get; }

    public async ValueTask DisposeAsync()
    {
        if (Interlocked.Exchange(ref _session, null) is { } session) await Engine.EndAsync(session).ConfigureAwait(false);
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

public sealed partial class Engine
{
    public async Task<Fixture> FixtureAsync(Resource<RelationalDatabaseConnection> database, bool dedicated = false, CancellationToken cancellationToken = default)
    {
        cancellationToken.ThrowIfCancellationRequested();
        JsonObject request = new()
        {
            ["jsonrpc"] = "2.0",
            ["id"] = 1,
            ["method"] = "fixture",
            ["params"] = new JsonObject
            {
                ["request"] = JsonNode.Parse(database.Request ?? throw new ArgumentException($"{database.Variable} states no PostgreSQL request", nameof(database))),
                ["instance"] = dedicated ? "own" : "shared",
            },
        };
        Process session = Attach("hold");
        try
        {
            await ReadResultAsync().ConfigureAwait(false);
            await session.StandardInput.WriteLineAsync(request.ToJsonString().AsMemory(), cancellationToken).ConfigureAwait(false);
            JsonNode? lease = await ReadResultAsync().ConfigureAwait(false);
            return new(session, database, lease!["values"]!.AsObject());
        }
        catch
        {
            await EndAsync(session).ConfigureAwait(false);
            throw;
        }

        async Task<JsonNode?> ReadResultAsync()
        {
            string line = await session.StandardOutput.ReadLineAsync(cancellationToken).ConfigureAwait(false)
                ?? throw new EngineException("The engine ended before it answered. It wrote the cause to standard error");
            JsonNode? response = JsonNode.Parse(line);
            return response?["error"] is { } error ? throw new EngineException($"{error["message"]} {error["data"]}".TrimEnd()) : response?["result"];
        }
    }
}
