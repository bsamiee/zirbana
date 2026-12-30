using Npgsql;
using NpgsqlTypes;
using Zirbana.ShopApp;

Uri address = new(Environment.GetEnvironmentVariable("DATABASE_URL")!);
string[] login = [.. address.UserInfo.Split(':').Select(Uri.UnescapeDataString)];
await using NpgsqlDataSource source = NpgsqlDataSource.Create(new NpgsqlConnectionStringBuilder { Host = address.Host, Port = address.Port, Username = login[0], Password = login[1], Database = "postgres" });
List<Queries.Db.ImportRow> rows = await Queries.Db.ImportAsync(source).ToListAsync();
if (rows is not [{ Medium: Queries.Db.Medium._7Inch, Media: [Queries.Db.Medium.Tape, null, _], Sides: [4, null], Price: 12.50m, Fee: { } fee }, { Media: null }]) throw new InvalidOperationException($"{rows[0]}");
if (fee.ToString() != "12345678901234567890123456789012.5") throw new InvalidOperationException($"{fee}");

await using NpgsqlConnection connection = await source.OpenConnectionAsync();
foreach (bool isKept in new[] { false, true })
{
    await using NpgsqlTransaction transaction = await connection.BeginTransactionAsync();
    foreach (Queries.Db.ImportRow row in rows)
    {
        Queries.Db.WriteSampleRow written = await Queries.Db.WriteSampleAsync(
            connection, row.Id, row.Title, row.Flagged, row.Tracks, row.Plays, row.Price, row.Fee, row.Loudness, row.Cover, row.Code, row.Released, row.SoldAt?.ToOffset(TimeSpan.FromHours(5)),
            row.Length, row.Details, row.Tags, row.Counts, row.Medium, row.Media, row.Sides, row.CatalogNote).SingleAsync();
        if ((written.SoldAt, written.Fee, written.Medium) != (row.SoldAt, row.Fee, row.Medium)) throw new InvalidOperationException($"{written}");
    }

    if (!isKept && await Queries.Db.ClearAsync(connection) != rows.Count) throw new InvalidOperationException("A statement without rows returns how many it changed");
    await (isKept ? transaction.CommitAsync() : transaction.RollbackAsync());
}

Queries.Db.OverlapRow overlap = await Queries.Db.OverlapAsync(source, [1, null], DateTimeOffset.UnixEpoch, [3], 7.5m, new(1, 4)).SingleAsync();
if (overlap is not { Grid: [1, null], HasThree: true, Rounded: { } rounded } || (overlap.At, overlap.Span, (decimal)rounded) != (DateTimeOffset.UnixEpoch, new NpgsqlRange<long>(1, true, 5, false), 8m)) throw new InvalidOperationException($"{overlap}");
