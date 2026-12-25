using System.Diagnostics;
using System.Text.Json.Nodes;

namespace Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

public sealed class Fixture : IAsyncDisposable
{
    private Process? session;

    internal Fixture(Process session, IReadOnlyDictionary<string, string> variables, RelationalDatabaseConnection connection) =>
        (this.session, Variables, Connection) = (session, variables, connection);

    public RelationalDatabaseConnection Connection { get; }

    public IReadOnlyDictionary<string, string> Variables { get; }

    public async ValueTask DisposeAsync()
    {
        if (Interlocked.Exchange(ref session, null) is { } held)
        {
            await Engine.EndAsync(held).ConfigureAwait(false);
        }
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
            await AnswerAsync(session, cancellationToken).ConfigureAwait(false);
            await session.StandardInput.WriteLineAsync(request.ToJsonString().AsMemory(), cancellationToken).ConfigureAwait(false);
            JsonNode? lease = await AnswerAsync(session, cancellationToken).ConfigureAwait(false);
            Dictionary<string, string> variables = lease!["values"]!.AsObject().ToDictionary(value => $"{database.Variable}_{value.Key}", static value => value.Value!.GetValue<string>());
            return new(session, variables, database.Read(name => variables.GetValueOrDefault(name)));
        }
        catch
        {
            await EndAsync(session).ConfigureAwait(false);
            throw;
        }
    }

    private static async Task<JsonNode?> AnswerAsync(Process session, CancellationToken cancellationToken)
    {
        string line = await session.StandardOutput.ReadLineAsync(cancellationToken).ConfigureAwait(false)
            ?? throw new EngineException("The engine ended before it answered. It wrote the cause to standard error");
        JsonNode? answer = JsonNode.Parse(line);
        return answer?["error"] is { } error ? throw new EngineException($"{error["message"]} {error["data"]}".TrimEnd()) : answer?["result"];
    }
}
