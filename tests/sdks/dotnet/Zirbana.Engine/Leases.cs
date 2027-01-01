using Zirbana;

// --- [OPERATIONS] ----------------------------------------------------------------------

internal static class Leases
{
    public static async Task<object> UseAsync(string folder)
    {
        Resource<RelationalDatabaseConnection> database = new("shop", "resource", "ZIRBANA_DB", RelationalDatabaseConnection.Read, """{"postgres":{"extensions":["pg_trgm"]}}""");
        try
        {
            await using OwnFixture fixture = await new Engine { Directory = folder, Executable = "node" }.OwnFixtureAsync([database]);
            RelationalDatabaseConnection leased = fixture[database];
            await fixture.CrashAsync();
            await fixture.ReleaseAsync();
            return new { database = leased.Database, port = leased.Port, variables = fixture.Variables };
        }
        catch (FixtureException error)
        {
            return new { code = error.Code, data = error.Class is { } asked ? new { @class = asked.Word } : (object?)error.Field };
        }
        catch (Exception error) when (error is ResourceException or EngineException { ExitStatus: null })
        {
            return "unreadable";
        }
        catch (EngineException error) when (error.ExitStatus is { ExitCode: not 0 })
        {
            return "ended";
        }
    }

    public static async Task<object> ShareAsync(string folder)
    {
        Resource<RelationalDatabaseConnection> database = new("shop", "resource", "ZIRBANA_DB", RelationalDatabaseConnection.Read, """{"postgres":{}}""");
        using CancellationTokenSource stop = new();
        Task<Fixture> late = LeaseAsync(stop.Token);
        await stop.CancelAsync();
        int cancelled = 0;
        try
        {
            await late;
        }
        catch (OperationCanceledException)
        {
            cancelled++;
        }

        Fixture[] fixtures = await Task.WhenAll(Enumerable.Range(0, 20).Select(_ => LeaseAsync(CancellationToken.None)));
        int foreign = 0;
        try
        {
            _ = fixtures[0][new Resource<RelationalDatabaseConnection>("api", database.Key, database.Variable, RelationalDatabaseConnection.Read)];
        }
        catch (KeyNotFoundException)
        {
            foreign++;
        }

        await Task.WhenAll(fixtures.Select(static fixture => fixture.ReleaseAsync()));
        return new { cancelled, foreign, leased = fixtures.Length };

        Task<Fixture> LeaseAsync(CancellationToken cancellation) => new Engine { Directory = folder, Executable = "node" }.FixtureAsync([database], cancellation);
    }
}
