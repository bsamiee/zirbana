using System.Text.Json;
using System.Text.Json.Nodes;
using Npgsql;
using Zirbana;

// --- [OPERATIONS] ----------------------------------------------------------------------

internal static class Databases
{
    // --- [STREAMS]

    public static async Task<object> FollowAsync(string path)
    {
        using JsonDocument contract = await Handlers.ReadAsync(path);
        return await Task.WhenAll(contract.RootElement.GetProperty("reads").EnumerateArray().Select(row => FollowRowAsync(contract.RootElement, row)));
    }

    private static async Task<object> FollowRowAsync(JsonElement contract, JsonElement row)
    {
        (string name, string channel) = (contract.GetProperty("stream").GetProperty("name").GetString()!, contract.GetProperty("channel").GetString()!);
        Dictionary<string, JsonElement> pages = row.GetProperty("pages").EnumerateArray().ToDictionary(static page => page.GetProperty("after").GetString()!);
        HashSet<string> late = [.. pages.Values.Where(static page => page.TryGetProperty("is_late", out _)).Select(static page => page.GetProperty("after").GetString()!)];
        List<string?[]> begun = [];
        await using PostgresServer server = new(Answer);
        string url = $"postgres://media@127.0.0.1:{server.Port}/media";
        StreamConnection stream = new("postgres", url, url, name, "media", false);
        TimeSpan? keepalive = row.TryGetProperty("keepalive_milliseconds", out JsonElement limit) ? TimeSpan.FromMilliseconds(limit.GetInt32()) : null;
        InitialPosition? from = row.TryGetProperty("from", out JsonElement stated) ? stated.ValueKind is JsonValueKind.Number ? InitialPosition.At(stated.GetInt64()) : InitialPosition.Start : null;
        string? after = row.TryGetProperty("after", out JsonElement cursor) ? cursor.GetString() : null;
        List<JsonNode?> events = [];
        string? fails = null;
        await using (IAsyncEnumerator<StreamItem<JsonElement>> reader = stream.ReadRecordsAsync(after, from, keepalive).GetAsyncEnumerator())
        {
            for (int wanted = row.GetProperty("events").GetArrayLength(); wanted > 0 && await reader.MoveNextAsync(); wanted--) events.Add(Show(reader.Current));
            if (row.TryGetProperty("fails", out _))
            {
                try
                {
                    await reader.MoveNextAsync();
                }
                catch (PostgresException refused)
                {
                    fails = refused.SqlState;
                }
            }
        }

        while (server.IsHeard) await Task.Delay(1);
        return new { events, fails, begun };

        Reply Answer(string sql, string?[] parameters)
        {
            if (sql.Contains("jobs.channel", StringComparison.Ordinal)) return channel;
            if (sql.Contains("jobs.stream_cursor", StringComparison.Ordinal))
            {
                begun.Add(parameters);
                return row.GetProperty("begins").GetProperty("cursor").GetString()!;
            }

            if (!sql.Contains("jobs.records", StringComparison.Ordinal)) return new Done();
            if (!pages.TryGetValue(parameters[1]!, out JsonElement page)) return """{"records":[]}""";
            if (page.TryGetProperty("fails", out JsonElement state)) return new Refusal(state.GetString()!);
            return late.Remove(parameters[1]!) ? new Announced("""{"records":[]}""", channel) : page.GetProperty("answer").GetRawText();
        }
    }

    private static JsonNode? Show(StreamItem<JsonElement> item) => item switch
    {
        StreamItem<JsonElement>.Record record => JsonSerializer.SerializeToNode(new
        {
            record = record.Cursor, position = record.Position, id = record.Id, key = record.Key, sent = Play.Text(record.Sent), headers = record.Headers, payload = record.Payload,
        }),
        StreamItem<JsonElement>.Gap gap => JsonSerializer.SerializeToNode(new { gap = gap.Cursor, lost = gap.Lost }),
        _ => JsonSerializer.SerializeToNode(new { keepalive = item.Cursor }),
    };

    public static async Task<object> ShareAsync(string path)
    {
        const string Channel = "media";
        using JsonDocument contract = await Handlers.ReadAsync(path);
        string page = contract.RootElement.GetProperty("reads").EnumerateArray().First(static row => row.TryGetProperty("after", out _)).GetProperty("pages")[0].GetRawText();
        int asked = 0;
        bool isSent = false;
        await using PostgresServer server = new((sql, parameters) => sql switch
        {
            _ when sql.Contains("jobs.channel", StringComparison.Ordinal) => Channel,
            _ when sql.Contains("jobs.records", StringComparison.Ordinal) => Records(parameters[1]!),
            _ => new Done(),
        });
        string url = $"postgres://media@127.0.0.1:{server.Port}/media";
        StreamConnection<Order> stream = new(new("postgres", url, url, "uploads", "media", false));
        IAsyncEnumerator<StreamItem<Order>>[] readers = [.. Enumerable.Range(0, 20).Select(_ => stream.ReadRecordsAsync("g/7").GetAsyncEnumerator())];
        await Task.WhenAll(readers.Select(static reader => reader.MoveNextAsync().AsTask()));
        (int quiet, asked) = (asked, 0);
        isSent = true;
        await server.NotifyAsync(Channel);
        await Task.WhenAll(readers.Select(static reader => reader.MoveNextAsync().AsTask()));
        int records = readers.Count(static reader => reader.Current is StreamItem<Order>.Record);
        int unreadable = readers.Count(static reader => reader.Current is StreamItem<Order>.Record record && Refuses(() => record.Payload));
        await Task.WhenAll(readers.Select(static reader => reader.DisposeAsync().AsTask()));
        while (server.IsHeard) await Task.Delay(1);
        return new { is_shared = quiet < readers.Length && asked < readers.Length, records, unreadable };

        Reply Records(string after)
        {
            Interlocked.Increment(ref asked);
            Thread.Sleep(50);
            return isSent && after is "g/7" ? JsonNode.Parse(page)!["answer"]!.ToJsonString() : """{"records":[]}""";
        }

        static bool Refuses(Func<Order> read)
        {
            try
            {
                read();
                return false;
            }
            catch (JsonException)
            {
                return true;
            }
        }
    }

    public static async Task<object> EndAsync()
    {
        const string Channel = "media";
        await using PostgresServer server = new(static (sql, _) => sql switch
        {
            _ when sql.Contains("jobs.channel", StringComparison.Ordinal) => Channel,
            _ when sql.Contains("jobs.records", StringComparison.Ordinal) => """{"records":[]}""",
            _ => new Done(),
        });
        string url = $"postgres://media@127.0.0.1:{server.Port}/media";
        StreamConnection stream = new("postgres", url, url, "uploads", "media", false);
        string[] ends = await Task.WhenAll(
            CloseAsync(stopping => stream.ReadRecordsAsync("g/7", keepalive: TimeSpan.MaxValue, stopping: stopping)),
            CloseAsync(cancelled => stream.ReadRecordsAsync("g/7", cancellationToken: cancelled)));
        while (server.IsHeard) await Task.Delay(1);
        return ends;

        static async Task<string> CloseAsync(Func<CancellationToken, IAsyncEnumerable<StreamItem<JsonElement>>> read)
        {
            using CancellationTokenSource closing = new();
            await using IAsyncEnumerator<StreamItem<JsonElement>> reader = read(closing.Token).GetAsyncEnumerator();
            await reader.MoveNextAsync();
            Task<bool> waiting = reader.MoveNextAsync().AsTask();
            await closing.CancelAsync();
            try
            {
                return await waiting ? "item" : "end";
            }
            catch (OperationCanceledException cancelled) when (cancelled.CancellationToken == closing.Token)
            {
                return "cancelled";
            }
        }
    }

    // --- [POSITIONS]

    public static async Task<object> ReplicateAsync(string path)
    {
        using JsonDocument contract = await Handlers.ReadAsync(path);
        JsonElement table = contract.RootElement;
        string position = table.GetProperty("position").GetString()!;
        object[] positions = await Task.WhenAll(table.GetProperty("positions").EnumerateArray().Select(row => PositionAsync(row)));
        object[] reads = await Task.WhenAll(table.GetProperty("reads").EnumerateArray().Select(row => ReadAsync(row)));
        return new { positions, reads };

        async Task<object> PositionAsync(JsonElement row)
        {
            await using PostgresServer writer = new((sql, _) => sql.Contains("wal_positions.current()", StringComparison.Ordinal) ? position : new Done());
            return await Connect(row, writer.Port, writer.Port).CurrentPositionAsync() + (row.TryGetProperty("is_alone", out _) && writer.Connections > 0 ? " asked" : "");
        }

        async Task<object> ReadAsync(JsonElement row)
        {
            bool isKnown = row.TryGetProperty("standby", out JsonElement stated);
            await using PostgresServer writer = new(static (_, _) => new Done());
            await using PostgresServer standby = new((sql, parameters) => AnswerStandby(stated, sql, parameters));
            if (isKnown && stated.ValueKind is JsonValueKind.Null) await standby.DisposeAsync();
            int port = standby.Port;
            RelationalDatabaseConnection database = Connect(row, port, writer.Port);
            string on = await database.ReadAfterAsync(row.GetProperty("after").GetString(), TimeSpan.FromSeconds(1), (connection, _) => Task.FromResult(connection.Port == port ? "read_url" : "pool_url"));
            return !isKnown && standby.Connections > 0 ? $"{on}, and the standby was asked" : on;
        }

        Reply AnswerStandby(JsonElement stated, string sql, string?[] parameters) => sql switch
        {
            _ when sql.StartsWith("WAIT", StringComparison.Ordinal) && stated.TryGetProperty("fails", out JsonElement state) => new Refusal(state.GetString()!),
            _ when sql.StartsWith($"WAIT FOR LSN '{table.GetProperty("lsn").GetString()}' WITH (TIMEOUT 1000, NO_THROW)", StringComparison.Ordinal) => stated.GetProperty("wait").GetString()!,
            _ when sql.Contains("wal_positions.is_reached", StringComparison.Ordinal) && parameters is [var asked] && asked == position => stated.GetProperty("is_reached").GetBoolean(),
            _ when sql.StartsWith("BEGIN", StringComparison.Ordinal) => new Done(),
            _ => new Refusal("0A000"),
        };

        static RelationalDatabaseConnection Connect(JsonElement row, int standby, int writer)
        {
            string pool = $"postgres://media@127.0.0.1:{writer}/media";
            string read = row.TryGetProperty("is_alone", out _) ? pool : $"postgres://media_reader@127.0.0.1:{standby}/media";
            return new("127.0.0.1", writer, "media", "", "media", pool, pool, read, false, null);
        }
    }
}
