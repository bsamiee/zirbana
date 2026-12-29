using System.Diagnostics;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

public sealed class FixtureException : EngineException
{
    internal FixtureException(JsonElement error) : base(error.GetProperty("message").GetString()!)
    {
        Code = error.GetProperty("code").GetInt32();
        Detail = error.TryGetProperty("data", out JsonElement data) ? data : null;
    }

    public int Code { get; }

    public JsonElement? Detail { get; }
}

public sealed class Fixture : IAsyncDisposable
{
    private Process? _session;

    internal Fixture(Process session, Resource<RelationalDatabaseConnection> database, JsonElement values)
    {
        _session = session;
        Variables = values.EnumerateObject().ToDictionary(pair => $"{database.Variable}_{pair.Name}", static pair => pair.Value.GetString()!, StringComparer.Ordinal);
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
            JsonElement lease = await ReadResultAsync().ConfigureAwait(false);
            return new(session, database, lease.GetProperty("values"));
        }
        catch
        {
            await EndAsync(session).ConfigureAwait(false);
            throw;
        }

        async Task<JsonElement> ReadResultAsync()
        {
            string line = await session.StandardOutput.ReadLineAsync(cancellationToken).ConfigureAwait(false)
                ?? throw new EngineException("The engine ended before it answered. It wrote the cause to standard error");
            JsonElement response = JsonElement.Parse(line);
            return response.TryGetProperty("error", out JsonElement error) ? throw new FixtureException(error) : response.GetProperty("result");
        }
    }
}
